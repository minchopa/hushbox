//! `mailto:` links from other programs. They come from web pages and
//! documents, so only the fields of a plain draft are passed on.

use url::Url;

/// Longest accepted link. Windows allows about 32,000 characters on a command
/// line, and Google's servers refuse much longer addresses.
pub const MAX_MAILTO_LEN: usize = 8 * 1024;

/// RFC 6068 fields a draft may take from a link. `attach` and the like, which
/// name files of this computer, are dropped.
const FIELDS: &[&str] = &["to", "cc", "bcc", "subject", "body", "in-reply-to"];

pub fn is_mailto(text: &str) -> bool {
    text.get(..7).is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
}

/// The link with only the allowed fields, or `None` if it cannot be used.
fn clean(raw: &str) -> Option<String> {
    if raw.len() > MAX_MAILTO_LEN || !is_mailto(raw) || raw.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    // Not `query_pairs`: in a mailto link "+" is a plus sign, not a space.
    let fields: Vec<&str> = url
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|field| {
            let name = field.split('=').next().unwrap_or("");
            FIELDS.iter().any(|allowed| allowed.eq_ignore_ascii_case(name))
        })
        .collect();
    let mut out = format!("mailto:{}", url.path());
    if !fields.is_empty() {
        out.push('?');
        out.push_str(&fields.join("&"));
    }
    Some(out)
}

/// Gmail's own address for `mailto` links, the one it registers in browsers.
/// It opens a draft; nothing is sent. `base` is the page of the account.
pub fn compose_url_at(base: &str, raw: &str) -> Option<String> {
    let mut url = Url::parse(base).ok()?;
    url.query_pairs_mut()
        .clear()
        .append_pair("extsrc", "mailto")
        .append_pair("url", &clean(raw)?);
    Some(url.into())
}

/// A link for a draft to one address.
pub fn draft_link(to: &str, subject: &str) -> String {
    let encode = |text: &str| -> String {
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@');
        text.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
    };
    format!("mailto:{}?subject={}", encode(to), encode(subject))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::GMAIL_ENTRY_URL;

    fn compose_url(raw: &str) -> Option<String> {
        compose_url_at(GMAIL_ENTRY_URL, raw)
    }

    #[test]
    fn an_answer_cannot_add_fields() {
        let raw = draft_link("a+b@example.invalid", "Re: 1+1 & x?bcc=c@example.invalid");
        let link = link(&raw);
        let url = Url::parse(&link).unwrap();
        assert_eq!(url.path(), "a%2Bb@example.invalid");
        let pairs: Vec<_> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs, [("subject".into(), "Re: 1+1 & x?bcc=c@example.invalid".into())]);
    }

    fn link(raw: &str) -> String {
        let url = Url::parse(&compose_url(raw).unwrap()).unwrap();
        assert_eq!((url.host_str(), url.path()), (Some("mail.google.com"), "/mail/u/0/"));
        let pairs: Vec<_> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs[0], ("extsrc".into(), "mailto".into()));
        assert_eq!(pairs.len(), 2);
        pairs[1].1.clone()
    }

    #[test]
    fn keeps_the_fields_of_a_draft() {
        let raw = "mailto:a+b@example.invalid,c@example.invalid?subject=1%2B1%20%26%20x&cc=d@example.invalid&body=a%0D%0Ab";
        assert_eq!(link(raw), raw);
        assert_eq!(link("mailto:"), "mailto:");
        assert_eq!(link("MAILTO:a@example.invalid"), "mailto:a@example.invalid");
        assert_eq!(link("mailto:?To=a@example.invalid"), "mailto:?To=a@example.invalid");
        assert_eq!(link("mailto:a@example.invalid?subject=안녕"), "mailto:a@example.invalid?subject=%EC%95%88%EB%85%95");
    }

    #[test]
    fn a_link_cannot_add_files_or_gmail_parameters() {
        assert_eq!(
            link("mailto:a@example.invalid?attach=/etc/passwd&Attachment=x&subject=s"),
            "mailto:a@example.invalid?subject=s"
        );
        assert_eq!(link("mailto:x&view=att&url=y#z"), "mailto:x&view=att&url=y");
    }

    #[test]
    fn refuses_what_is_not_a_link() {
        let long = format!("mailto:{}", "a".repeat(MAX_MAILTO_LEN));
        for bad in ["", "mailto", "a@example.invalid", "https://example.com/", "mailto:a\nb", "mailto:a\0", "메일보내", &long] {
            assert!(compose_url(bad).is_none(), "{} bytes", bad.len());
        }
        assert!(compose_url(&long[..MAX_MAILTO_LEN]).is_some());
    }
}
