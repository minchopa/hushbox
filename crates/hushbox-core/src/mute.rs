//! Senders whose new mail makes no notification: the `mute` list of the
//! config file. The mail itself stays on the list and in the unread count.
//!
//! An entry is one address (`name@example.com`) or a domain (`@example.com`,
//! also written `example.com`), which covers its subdomains.

/// Entries kept. It also bounds what the settings screen is sent.
pub const MAX_MUTED: usize = 500;

/// Longest address there is.
const MAX_ENTRY: usize = 254;

/// The entry as it is stored and compared: lower case, a domain with `@` in
/// front. None if it can name nobody.
pub fn normalize(entry: &str) -> Option<String> {
    let entry = entry.trim().to_lowercase();
    if entry.len() > MAX_ENTRY || entry.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (name, host) = entry.split_once('@').unwrap_or(("", entry.as_str()));
    let host_chars = |c: char| c.is_alphanumeric() || matches!(c, '-' | '.' | '_');
    let is_host = !host.is_empty() && !host.starts_with('.') && !host.ends_with('.') && host.chars().all(host_chars);
    // A single word is a mistake, not a domain, unless it was written with `@`.
    let is_host = is_host && (entry.contains('@') || host.contains('.'));
    if !is_host {
        return None;
    }
    Some(format!("{name}@{host}"))
}

/// Cuts a list read from the file to what the settings screen can be sent in
/// one IPC frame. An entry that is too long, or holds control characters, can
/// name nobody.
pub fn bound(entries: &mut Vec<String>) {
    entries.retain(|e| e.len() <= MAX_ENTRY && !e.chars().any(char::is_control));
    entries.truncate(MAX_MUTED);
}

/// The domain entry that covers `address`.
pub fn domain_of(address: &str) -> Option<String> {
    let (_, host) = address.rsplit_once('@')?;
    normalize(&format!("@{host}"))
}

/// Whether mail from `address` is silent.
pub fn is_muted(entries: &[String], address: &str) -> bool {
    let address = address.trim().to_lowercase();
    let Some((_, host)) = address.rsplit_once('@') else {
        return false;
    };
    entries.iter().filter_map(|e| normalize(e)).any(|entry| match entry.strip_prefix('@') {
        Some(domain) => host == domain || host.strip_suffix(domain).is_some_and(|sub| sub.ends_with('.')),
        None => entry == address,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|e| e.to_string()).collect()
    }

    #[test]
    fn entries_have_one_form() {
        for (raw, stored) in [
            (" News@Shop.Example ", "news@shop.example"),
            ("shop.example", "@shop.example"),
            ("@Shop.Example", "@shop.example"),
            ("@localhost", "@localhost"),
        ] {
            assert_eq!(normalize(raw).as_deref(), Some(stored), "{raw}");
        }
        for bad in ["", " ", "@", "a@", "a@@b.example", "a b@c.example", "shop", ".example", "@example.", "a@b.example\n@c", "*@b.*"] {
            assert_eq!(normalize(bad), None, "{bad:?}");
        }
        assert_eq!(normalize(&"a".repeat(300)), None);
    }

    #[test]
    fn an_address_entry_covers_only_that_address() {
        let entries = list(&["News@shop.example"]);
        assert!(is_muted(&entries, "news@SHOP.example"));
        for other in ["new@shop.example", "xnews@shop.example", "news@shop.example.evil", "news@a.shop.example", "", "shop.example"] {
            assert!(!is_muted(&entries, other), "{other}");
        }
    }

    #[test]
    fn a_domain_entry_covers_its_subdomains_only() {
        let entries = list(&["@shop.example", "garbage", ""]);
        for muted in ["a@shop.example", "b@mail.shop.example", "B@Mail.Shop.Example"] {
            assert!(is_muted(&entries, muted), "{muted}");
        }
        for other in ["a@myshop.example", "a@shop.example.org", "shop.example@b.example", "a@example"] {
            assert!(!is_muted(&entries, other), "{other}");
        }
        assert_eq!(domain_of("x@Shop.Example").as_deref(), Some("@shop.example"));
        assert_eq!(domain_of("nobody"), None);
    }
}
