//! What the user is told when an update fails. The updater's own reasons are
//! English and precise; they stay in the log and beside this sentence.

/// One or two sentences: what went wrong and, where it helps, what to do.
pub fn explain(reason: &str) -> &'static str {
    let has = |words: &[&str]| words.iter().any(|word| reason.contains(word));
    let os_error = |codes: &[u32]| codes.iter().any(|code| reason.contains(&format!("(os error {code})")));
    // The order matters: a failed request names the file it was for.
    if has(&["407", "proxy auth", "Proxy Auth"]) {
        "회사 프록시가 로그인을 요구해 GitHub에 연결하지 못했습니다."
    } else if has(&["certificate", "UnknownIssuer"]) {
        "GitHub의 보안 인증서를 확인하지 못했습니다. 회사 네트워크가 연결을 검사하고 있을 수 있습니다."
    } else if has(&["redirect"]) {
        "네트워크가 GitHub 대신 다른 곳으로 연결했습니다. 회사 네트워크가 막았을 수 있습니다."
    } else if has(&["HTTP 403", "HTTP 429", "HTTP 451"]) {
        "GitHub가 요청을 거절했습니다. 잠시 뒤 다시 시도하세요."
    } else if has(&["HTTP 4", "HTTP 5", "release JSON"]) {
        "GitHub에서 파일을 받지 못했습니다. 잠시 뒤 다시 시도하세요."
    } else if has(&["error sending request", "body", "http client"]) {
        "GitHub에 연결하지 못했습니다. 인터넷 연결이나 회사 네트워크, 보안 프로그램의 차단을 확인하세요."
    } else if has(&["checksum mismatch", "ignature", "SHA256SUMS", "larger than", "reports another version"]) {
        "받은 파일이 공개된 파일과 달라 설치하지 않았습니다."
    } else if os_error(&[28, 112]) {
        "디스크 공간이 부족합니다."
    } else if has(&["another update is running", "unfinished", "undone first"]) {
        "앞선 업데이트가 아직 정리되지 않았습니다. Hushbox를 다시 시작한 뒤 시도하세요."
    } else if has(&["the new version"]) && !has(&["start the new version"]) {
        "새 버전이 제대로 시작되지 않았습니다. 보안 프로그램이 막았을 수 있습니다."
    } else if os_error(&[2, 5, 13, 32, 33, 225, 226, 1260]) || has(&["--version", "is not staged"]) {
        "새 파일을 쓰거나 실행하지 못했습니다. V3 같은 보안 프로그램이 막았는지 확인하세요."
    } else {
        "업데이트 중 문제가 생겼습니다."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_failure_has_its_sentence() {
        for (reason, word) in [
            ("SHA256SUMS: error sending request: client error (Connect): tunnel error: proxy authorization required", "프록시"),
            ("error sending request: client error (Connect): invalid peer certificate: UnknownIssuer", "인증서"),
            ("SHA256SUMS: error following redirect: redirect to a host that is not allowed", "다른 곳"),
            ("SHA256SUMS: HTTP 403", "거절"),
            ("SHA256SUMS: HTTP 404", "받지 못했습니다"),
            ("SHA256SUMS: error sending request: operation timed out", "연결하지 못했습니다"),
            ("hushbox-viewer-0.6.1-x86_64-pc-windows-msvc.exe: checksum mismatch", "공개된 파일과 달라"),
            ("write staged file: 디스크 공간이 부족합니다. (os error 112)", "디스크"),
            ("replace hushbox-viewer.exe: 액세스가 거부되었습니다. (os error 5)", "V3"),
            ("x.exe: start: 바이러스가 있습니다. (os error 225)", "V3"),
            ("x.exe: --version timed out", "V3"),
            ("start the new version: (os error 5)", "V3"),
            ("the new version did not get ready in time", "시작되지 않았습니다"),
            ("another update is running", "다시 시작"),
            ("something else", "문제가 생겼습니다"),
        ] {
            assert!(explain(reason).contains(word), "{reason}: {}", explain(reason));
        }
    }
}
