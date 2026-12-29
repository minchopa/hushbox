//! Release check, download and verification against a loopback server.

mod support;

use hushbox_update::check::{check, CheckRecord, Outcome};
use hushbox_update::fetch::{download, Endpoints, MAX_API_BYTES, MAX_BINARY_BYTES, MAX_SIG_BYTES, MAX_SUMS_BYTES};
use hushbox_update::install::{Binary, StageEvent};
use hushbox_update::proxy::SystemProxies;
use hushbox_update::reason::explain;
use hushbox_update::version::Version;
use sha2::{Digest, Sha256};
use support::*;

const NOW: u64 = 1_800_000_000;

async fn ask(server: &Server, etag: Option<&str>) -> Outcome {
    let endpoints = server.endpoints();
    check(&endpoints.client(OLD).await.unwrap(), &endpoints, etag, NOW).await
}

/// What a daemon of version `OLD` would offer after this answer.
async fn offered(server: &Server) -> Option<Version> {
    let mut record = CheckRecord::default();
    record.apply(&ask(server, None).await, NOW);
    record.newer_than(OLD)
}

async fn stage(server: &Server, release: &Release, t: &TestInstall) -> Result<Vec<StageEvent>, String> {
    let mut events = Vec::new();
    t.install
        .stage(&server.endpoints(), &release.key(), OLD, NEW, &TextProbe, |e| events.push(e))
        .await?;
    Ok(events)
}

/// Staging must fail, leave the installed pair alone and delete its files.
async fn assert_rejected(server: &Server, release: &Release, expect: &str) {
    let t = TestInstall::new();
    let error = stage(server, release, &t).await.unwrap_err();
    assert!(error.contains(expect), "{error:?} does not mention {expect:?}");
    assert!(t.is_pair(OLD));
    assert!(!t.staging().join("new").exists());
}

#[tokio::test]
async fn check_finds_a_newer_release_without_credentials() {
    let server = Server::start();
    Release::new().publish(&server, NEW);
    assert_eq!(offered(&server).await, Some(NEW));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let head = requests[0].to_lowercase();
    assert!(head.contains("user-agent: hushbox/0.1.0"));
    assert!(head.contains("accept: application/vnd.github+json"));
    for forbidden in ["cookie:", "authorization:", "referer:"] {
        assert!(!head.contains(forbidden), "{head}");
    }
}

#[tokio::test]
async fn unusable_releases_are_not_offered() {
    let server = Server::start();
    for (tag, draft, prerelease) in [
        ("v0.1.0", false, false),
        ("v0.0.9", false, false),
        ("v0.2.0", true, false),
        ("v0.2.0", false, true),
        ("v0.2.0-rc1", false, false),
        ("0.2.0", false, false),
        ("v0.2.0/../../evil", false, false),
    ] {
        server.route(LATEST, release_json(tag, draft, prerelease));
        assert_eq!(offered(&server).await, None, "{tag} {draft} {prerelease}");
    }
    // Missing flags are not read as "published".
    server.route(LATEST, Reply::ok(r#"{"tag_name":"v0.2.0"}"#));
    assert_eq!(offered(&server).await, None);
}

#[tokio::test]
async fn etag_and_not_modified() {
    let server = Server::start();
    server.route(LATEST, release_json("v0.2.0", false, false));
    let mut record = CheckRecord::default();
    record.apply(&ask(&server, None).await, NOW);
    assert_eq!(record.etag.as_deref(), Some("\"abc\""));

    server.route(LATEST, Reply::status(304, ""));
    let outcome = ask(&server, record.etag.as_deref()).await;
    assert_eq!(outcome, Outcome::NotModified);
    assert!(server.requests()[1].to_lowercase().contains("if-none-match: \"abc\""));
    record.apply(&outcome, NOW + 90_000);
    assert_eq!(record.newer_than(OLD), Some(NEW));
    // A 304 nobody asked for is no answer.
    assert!(matches!(ask(&server, None).await, Outcome::Failed(_)));
}

#[tokio::test]
async fn check_errors() {
    let server = Server::start();
    server.route(
        LATEST,
        Reply::status(403, "")
            .header("x-ratelimit-remaining", "0")
            .header("x-ratelimit-reset", (NOW + 900).to_string()),
    );
    assert_eq!(ask(&server, None).await, Outcome::RateLimited { until: NOW + 900 });
    server.route(LATEST, Reply::status(429, "").header("retry-after", "60"));
    assert_eq!(ask(&server, None).await, Outcome::RateLimited { until: NOW + 60 });
    for reply in [Reply::status(403, ""), Reply::status(500, ""), Reply::status(503, ""), Reply::ok("<html>")] {
        server.route(LATEST, reply);
        assert!(matches!(ask(&server, None).await, Outcome::Failed(_)));
    }
    // No release published yet.
    server.route(LATEST, Reply::status(404, "{}"));
    assert_eq!(ask(&server, None).await, Outcome::Latest { version: None, etag: None });
    // Nobody listens.
    let endpoints = Endpoints::loopback("http://127.0.0.1:1").unwrap();
    let outcome = check(&endpoints.client(OLD).await.unwrap(), &endpoints, None, NOW).await;
    assert!(matches!(outcome, Outcome::Failed(_)));
}

#[tokio::test]
async fn api_answer_is_limited() {
    let server = Server::start();
    let big = vec![b' '; MAX_API_BYTES as usize + 1];
    server.route(LATEST, Reply::ok(big.clone()));
    assert!(matches!(ask(&server, None).await, Outcome::Failed(e) if e.contains("larger")));
    server.route(LATEST, Reply { no_length: true, ..Reply::ok(big) });
    assert!(matches!(ask(&server, None).await, Outcome::Failed(e) if e.contains("larger")));
}

#[tokio::test]
async fn stages_a_signed_release() {
    let (server, release, t) = (Server::start(), Release::new(), TestInstall::new());
    release.publish(&server, NEW);
    // Leftovers of an earlier, interrupted attempt.
    t.install.prepare_staging().unwrap();
    std::fs::write(t.staging().join("new/hushbox-daemon.part"), b"junk").unwrap();

    let events = stage(&server, &release, &t).await.unwrap();
    assert_eq!(events.last(), Some(&StageEvent::Downloaded));
    assert!(events.contains(&StageEvent::Progress(100)));
    let mut files: Vec<_> = std::fs::read_dir(t.staging().join("new"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, [Binary::Daemon.file_name(), Binary::Viewer.file_name()]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &str| std::fs::metadata(t.staging().join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(""), 0o700);
        assert_eq!(mode("new"), 0o700);
        assert_eq!(mode("new/hushbox-daemon"), 0o755);
    }
    // Only constant paths were requested, never a URL from the API answer.
    let mut paths = server.paths();
    paths.sort();
    let mut expected = vec![
        asset_path(NEW, "SHA256SUMS"),
        asset_path(NEW, "SHA256SUMS.minisig"),
        asset(Binary::Daemon, NEW),
        asset(Binary::Viewer, NEW),
    ];
    expected.sort();
    assert_eq!(paths, expected);
    assert!(t.is_pair(OLD));
}

#[tokio::test]
async fn older_or_equal_versions_are_never_staged() {
    let (server, release, t) = (Server::start(), Release::new(), TestInstall::new());
    release.publish(&server, OLD);
    for current in [OLD, NEW] {
        let r = t
            .install
            .stage(&server.endpoints(), &release.key(), current, OLD, &TextProbe, |_| ())
            .await;
        assert!(r.is_err());
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn tampered_files_are_rejected() {
    let (server, release) = (Server::start(), Release::new());
    for binary in Binary::SWAP_ORDER {
        release.publish(&server, NEW);
        let mut body = program(binary, NEW);
        *body.last_mut().unwrap() ^= 1;
        server.route(&asset(binary, NEW), Reply::ok(body));
        assert_rejected(&server, &release, "checksum mismatch").await;
    }
}

#[tokio::test]
async fn sums_must_be_signed_by_our_key() {
    let (server, release) = (Server::start(), Release::new());
    let sums_path = asset_path(NEW, "SHA256SUMS");
    let sig_path = asset_path(NEW, "SHA256SUMS.minisig");

    // Attacker replaces a binary and fixes SHA256SUMS, but cannot sign it.
    release.publish(&server, NEW);
    let evil = b"#!/bin/sh\necho hushbox-daemon 0.2.0\nevil\n".to_vec();
    let sums = format!(
        "{}  {}\n{}  {}\n",
        hash(&program(Binary::Viewer, NEW)),
        asset_name(Binary::Viewer, NEW),
        hash(&evil),
        asset_name(Binary::Daemon, NEW),
    );
    server.route(&asset(Binary::Daemon, NEW), Reply::ok(evil));
    server.route(&sums_path, Reply::ok(sums.clone()));
    assert_rejected(&server, &release, "signature").await;
    // ... or signs it with another key.
    server.route(&sig_path, Reply::ok(Release::new().sign(sums.as_bytes())));
    assert_rejected(&server, &release, "signature").await;
    // ... or removes the signature.
    server.route(&sig_path, Reply::status(404, ""));
    assert_rejected(&server, &release, "SHA256SUMS.minisig: HTTP 404").await;
    // No binary was requested in any of these cases.
    assert!(!server.paths().contains(&asset(Binary::Daemon, NEW)));
}

#[tokio::test]
async fn signed_sums_of_another_release_are_rejected() {
    let (server, release) = (Server::start(), Release::new());
    release.publish(&server, NEW);
    let old = Version::new(0, 1, 5);
    let sums: String = Binary::SWAP_ORDER
        .iter()
        .map(|b| format!("{}  {}\n", hash(&program(*b, old)), asset_name(*b, old)))
        .collect();
    release.publish_sums(&server, NEW, sums);
    assert_rejected(&server, &release, "no entry").await;
}

#[tokio::test]
async fn wrong_version_inside_the_binary_is_rejected_before_the_swap() {
    let (server, release) = (Server::start(), Release::new());
    release.publish(&server, NEW);
    let wrong = program(Binary::Daemon, Version::new(0, 1, 9));
    let viewer = program(Binary::Viewer, NEW);
    server.route(&asset(Binary::Daemon, NEW), Reply::ok(wrong.clone()));
    release.publish_sums(
        &server,
        NEW,
        format!(
            "{}  {}\n{}  {}\n",
            hash(&wrong),
            asset_name(Binary::Daemon, NEW),
            hash(&viewer),
            asset_name(Binary::Viewer, NEW)
        ),
    );
    assert_rejected(&server, &release, "another version").await;
}

#[tokio::test]
async fn redirects_are_limited_and_pinned() {
    let (server, release) = (Server::start(), Release::new());
    release.publish(&server, NEW);
    let path = asset(Binary::Viewer, NEW);
    let body = Reply::ok(program(Binary::Viewer, NEW));

    // Three hops on an allowed host are fine.
    server.route(&path, Reply::redirect("/hop1"));
    server.route("/hop1", Reply::redirect("/hop2"));
    server.route("/hop2", Reply::redirect(format!("{}/hop3", server.base())));
    server.route("/hop3", body.clone());
    stage(&server, &release, &TestInstall::new()).await.unwrap();

    // A fourth is not.
    server.route("/hop3", Reply::redirect("/hop4"));
    server.route("/hop4", body.clone());
    assert_rejected(&server, &release, "too many redirects").await;
    assert!(!server.paths().contains(&"/hop4".to_string()));

    // Another host is refused before it is contacted, on every request.
    let elsewhere = format!("http://localhost:{}/elsewhere", server.port);
    server.route("/elsewhere", body);
    server.route(&path, Reply::redirect(elsewhere.clone()));
    assert_rejected(&server, &release, "not allowed").await;
    server.route(&asset_path(NEW, "SHA256SUMS"), Reply::redirect(elsewhere.clone()));
    assert_rejected(&server, &release, "not allowed").await;
    server.route(LATEST, Reply::redirect(elsewhere));
    assert!(matches!(ask(&server, None).await, Outcome::Failed(e) if e.contains("not allowed")));
    assert!(!server.paths().contains(&"/elsewhere".to_string()));
}

#[tokio::test]
async fn size_limits() {
    let (server, release) = (Server::start(), Release::new());
    for (name, limit) in [("SHA256SUMS", MAX_SUMS_BYTES), ("SHA256SUMS.minisig", MAX_SIG_BYTES)] {
        for no_length in [false, true] {
            release.publish(&server, NEW);
            let body = vec![b'a'; limit as usize + 1];
            server.route(&asset_path(NEW, name), Reply { no_length, ..Reply::ok(body) });
            assert_rejected(&server, &release, "larger than").await;
        }
    }
    // An announced size over the limit ends the download at once.
    release.publish(&server, NEW);
    let huge = Reply { claimed_length: Some(MAX_BINARY_BYTES + 1), ..Reply::ok("x") };
    server.route(&asset(Binary::Viewer, NEW), huge);
    assert_rejected(&server, &release, "larger than").await;

    // Without an announced size the running total is what counts.
    let t = TestInstall::new();
    let dest = t.dir.join("file.part");
    let body = vec![7u8; 5000];
    server.route("/f", Reply { no_length: true, ..Reply::ok(body.clone()) });
    let endpoints = server.endpoints();
    let client = endpoints.client(OLD).await.unwrap();
    let url = format!("{}/f", server.base());
    let sha = Sha256::digest(&body).into();
    assert!(download(&client, &url, &dest, &sha, 4999, |_| ()).await.is_err());
    assert!(!dest.exists());
    download(&client, &url, &dest, &sha, 5000, |_| ()).await.unwrap();
    // The destination must be new.
    assert!(download(&client, &url, &dest, &sha, 5000, |_| ()).await.is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), body);
}

#[tokio::test]
async fn broken_transfers_are_rejected() {
    let (server, release) = (Server::start(), Release::new());
    release.publish(&server, NEW);
    let path = asset(Binary::Daemon, NEW);
    let body = program(Binary::Daemon, NEW);
    let cut = Reply { claimed_length: Some(body.len() as u64), ..Reply::ok(&body[..10]) };
    server.route(&path, cut);
    assert_rejected(&server, &release, "hushbox-daemon").await;
    // Cut off, but looking complete to HTTP.
    server.route(&path, Reply { no_length: true, ..Reply::ok(&body[..10]) });
    assert_rejected(&server, &release, "checksum mismatch").await;
    server.route(&path, Reply::status(503, ""));
    assert_rejected(&server, &release, "HTTP 503").await;
}

/// An office shares one address, and GitHub's API allows it 60 requests an
/// hour. The website has no such limit.
#[tokio::test]
async fn website_answers_when_the_api_does_not() {
    let server = Server::start();
    let page = |tag: &str| {
        let tag_page = format!("/minchopa/hushbox/releases/tag/{tag}");
        server.route(&tag_page, Reply::ok("<html>"));
        server.route("/minchopa/hushbox/releases/latest", Reply::redirect(tag_page));
    };
    let limited = || Reply::status(403, "").header("x-ratelimit-remaining", "0");
    for api in [limited(), Reply::status(500, ""), Reply::ok("<html>blocked</html>")] {
        server.route(LATEST, api);
        page("v0.2.0");
        assert_eq!(offered(&server).await, Some(NEW));
        page("v0.1.0");
        assert_eq!(offered(&server).await, None);
    }
    // Anything but a plain version page keeps the first answer.
    server.route(LATEST, limited());
    for tag in ["v0.2.0-rc1", "v0.2.0/../../evil", "latest"] {
        page(tag);
        assert!(matches!(ask(&server, None).await, Outcome::RateLimited { .. }), "{tag}");
    }
    server.route("/minchopa/hushbox/releases/latest", Reply::ok("<html>sign in to the network</html>"));
    assert!(matches!(ask(&server, None).await, Outcome::RateLimited { .. }));
    // A withdrawn or missing release is an answer: the website is not asked.
    page("v0.2.0");
    server.route(LATEST, Reply::status(404, "{}"));
    assert_eq!(offered(&server).await, None);
}

/// Nobody listens at the address itself; only the proxy leads there.
#[tokio::test]
async fn requests_go_through_the_proxy_of_the_system() {
    let proxy = Server::start();
    let target = "http://127.0.0.1:1";
    let endpoints = Endpoints::loopback(target).unwrap();
    proxy.route(&format!("{target}{LATEST}"), release_json("v0.2.0", false, false));

    let proxies = SystemProxies::default();
    let route = |url: String| [("127.0.0.1".to_string(), url.parse().unwrap())].into();
    proxies.set(route(proxy.base()));
    let client = endpoints.client_with(OLD, &proxies).unwrap();
    let outcome = check(&client, &endpoints, None, NOW).await;
    assert!(matches!(outcome, Outcome::Latest { version: Some(NEW), .. }), "{outcome:?}");

    // The proxy setting may change while a client is in use.
    proxies.set(Default::default());
    assert!(matches!(check(&client, &endpoints, None, NOW).await, Outcome::Failed(_)));
}

/// The sentences are chosen by the text of real errors.
#[tokio::test]
async fn failures_are_explained() {
    let (server, release, t) = (Server::start(), Release::new(), TestInstall::new());
    let install = |endpoints: Endpoints| {
        let (key, install) = (release.key(), t.install.clone());
        async move {
            let error = install.stage(&endpoints, &key, OLD, NEW, &TextProbe, |_| ()).await.unwrap_err();
            explain(&error)
        }
    };
    assert!(install(Endpoints::loopback("http://127.0.0.1:1").unwrap()).await.contains("연결하지 못했습니다"));
    assert!(install(server.endpoints()).await.contains("받지 못했습니다"));
    let sums = asset_path(NEW, "SHA256SUMS");
    server.route(&sums, Reply::redirect("http://blocked.example/why"));
    assert!(install(server.endpoints()).await.contains("다른 곳"));
    release.publish(&server, NEW);
    server.route(&sums, Reply::ok("<html>blocked</html>"));
    assert!(install(server.endpoints()).await.contains("공개된 파일과 달라"));
    release.publish(&server, NEW);
    server.route(&asset(Binary::Viewer, NEW), Reply::ok("<html>blocked</html>"));
    assert!(install(server.endpoints()).await.contains("공개된 파일과 달라"));
}

/// A company proxy that wants a sign-in, for a real HTTPS address.
#[tokio::test]
async fn proxy_that_wants_a_password_is_explained() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0u8; 2048]);
            let _ = stream.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n");
        }
    });
    let endpoints = Endpoints::production();
    let proxies = SystemProxies::default();
    proxies.set(["github.com", "api.github.com"].map(|h| (h.to_string(), address.parse().unwrap())).into());
    let client = endpoints.client_with(OLD, &proxies).unwrap();
    let Outcome::Failed(reason) = check(&client, &endpoints, None, NOW).await else { panic!("no answer expected") };
    assert!(explain(&reason).contains("프록시가 로그인"), "{reason}");
}
