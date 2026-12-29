use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AtomEntry {
    pub id: String,
    pub title: String,
    /// Name of the sender, or the address if there is no name.
    pub author: Option<String>,
    /// Address of the sender.
    pub email: Option<String>,
    pub link: Option<String>,
    pub modified: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AtomFeed {
    pub title: Option<String>,
    /// Unread mails in the inbox. The feed itself lists only the newest.
    pub full_count: Option<usize>,
    pub entries: Vec<AtomEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomError {
    NotXml(String),
    NotAtomFeed,
}

impl std::fmt::Display for AtomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AtomError::NotXml(e) => write!(f, "not valid XML: {e}"),
            AtomError::NotAtomFeed => write!(f, "document is not an Atom feed"),
        }
    }
}

pub fn parse_atom(input: &str) -> Result<AtomFeed, AtomError> {
    let trimmed = input.trim_start_matches('\u{feff}').trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return Err(AtomError::NotAtomFeed);
    }
    let doc = roxmltree::Document::parse(trimmed).map_err(|e| AtomError::NotXml(e.to_string()))?;
    let root = doc.root_element();
    if !local_name_is(root.tag_name().name(), "feed") {
        return Err(AtomError::NotAtomFeed);
    }

    let mut feed_title = None;
    let mut full_count = None;
    let mut entries = Vec::new();
    for child in root.children().filter(|n| n.is_element()) {
        let name = child.tag_name().name();
        if local_name_is(name, "title") && feed_title.is_none() {
            feed_title = child.text().map(|s| s.trim().to_string());
        } else if local_name_is(name, "fullcount") {
            full_count = child.text().and_then(|s| s.trim().parse().ok());
        } else if local_name_is(name, "entry") {
            let mut id = None;
            let mut title = None;
            let mut author = None;
            let mut email = None;
            let mut link = None;
            let mut modified = None;
            let mut summary = None;
            for e in child.children().filter(|n| n.is_element()) {
                let n = e.tag_name().name();
                if local_name_is(n, "id") && id.is_none() {
                    id = e.text().map(|s| s.trim().to_string());
                } else if local_name_is(n, "title") && title.is_none() {
                    title = e.text().map(|s| s.trim().to_string());
                } else if local_name_is(n, "author") && author.is_none() {
                    let part = |name| {
                        e.children()
                            .find(|c| local_name_is(c.tag_name().name(), name))
                            .and_then(|c| c.text())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    };
                    email = part("email");
                    author = part("name").or_else(|| email.clone());
                } else if local_name_is(n, "link") && link.is_none() {
                    let rel = e.attribute("rel").unwrap_or("alternate");
                    if local_name_is(rel, "alternate") {
                        link = e.attribute("href").map(|s| s.trim().to_string());
                    }
                } else if local_name_is(n, "modified") && modified.is_none() {
                    modified = e.text().map(|s| s.trim().to_string());
                } else if local_name_is(n, "summary") && summary.is_none() {
                    summary = e.text().map(|s| s.trim().to_string());
                }
            }
            if let Some(id) = id {
                entries.push(AtomEntry {
                    id,
                    title: title.unwrap_or_default(),
                    author,
                    email,
                    link,
                    modified,
                    summary,
                });
            }
        }
    }
    Ok(AtomFeed {
        title: feed_title,
        full_count,
        entries,
    })
}

fn local_name_is(name: &str, expected: &str) -> bool {
    name.rsplit(':').next().unwrap_or(name).eq_ignore_ascii_case(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<feed version="0.3" xmlns="http://purl.org/atom/ns#">
  <title>Gmail - Inbox for test@example.invalid</title>
  <fullcount>37</fullcount>
  <entry>
    <title>Hello &amp; welcome</title>
    <summary>First line</summary>
    <link rel="alternate" type="text/html" href="https://mail.google.com/mail?account_id=1&amp;message_id=2" />
    <modified>2026-12-17T01:00:00Z</modified>
    <id>tag:gmail.google.com,2004:2</id>
    <author><name>Kim</name><email>kim@example.invalid</email></author>
  </entry>
  <entry>
    <title>Second</title>
    <id>tag:gmail.google.com,2004:3</id>
    <author><name></name><email>lee@example.invalid</email></author>
  </entry>
</feed>"##;

    #[test]
    fn parses_gmail_feed() {
        let feed = parse_atom(SAMPLE).unwrap();
        assert_eq!(feed.title.as_deref(), Some("Gmail - Inbox for test@example.invalid"));
        assert_eq!((feed.entries.len(), feed.full_count), (2, Some(37)));
        assert_eq!(feed.entries[0].email.as_deref(), Some("kim@example.invalid"));
        assert_eq!(feed.entries[0].id, "tag:gmail.google.com,2004:2");
        assert_eq!(feed.entries[0].title, "Hello & welcome");
        assert_eq!(
            feed.entries[0].link.as_deref(),
            Some("https://mail.google.com/mail?account_id=1&message_id=2")
        );
        assert!(feed.entries[1].link.is_none());
        assert_eq!(feed.entries[0].author.as_deref(), Some("Kim"));
        assert_eq!(feed.entries[1].author.as_deref(), Some("lee@example.invalid"));
    }

    #[test]
    fn rejects_html() {
        let html = "<!doctype html><html><body>Sign in</body></html>";
        assert!(matches!(parse_atom(html), Err(AtomError::NotAtomFeed)));
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(parse_atom("not xml at all"), Err(AtomError::NotXml(_))));
    }
}
