use crate::atom::AtomEntry;
use crate::preview::{MailPreview, MAX_PREVIEWS};

/// Tracks seen Atom entry ids per account. The first poll establishes a
/// baseline and never notifies. Later polls notify only unseen ids; more than
/// 20 new entries collapse into a single summary count.
#[derive(Debug, Default, Clone)]
pub struct NewMailTracker {
    seen: Option<Vec<String>>,
    /// Latest `modified` time (UTC, RFC 3339) seen so far.
    newest: Option<String>,
    max_reported: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Notification {
    Baseline { count: usize },
    None,
    /// `mails`: the newest of them, at most `MAX_PREVIEWS`.
    New { count: usize, mails: Vec<MailPreview> },
}

impl NewMailTracker {
    pub fn new(max_reported: usize) -> Self {
        Self {
            seen: None,
            newest: None,
            max_reported: if max_reported == 0 { 20 } else { max_reported },
        }
    }

    pub fn observe(&mut self, entries: &[AtomEntry]) -> Notification {
        let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        // The feed lists only the newest 20 unread messages, so reading one pulls an older,
        // never-seen message in. Only entries at least as recent as the last poll are new mail.
        let newest_before = self.newest.clone();
        let is_recent = |e: &AtomEntry| match (&e.modified, &newest_before) {
            (Some(m), Some(n)) => m >= n,
            _ => true,
        };
        if let Some(latest) = entries.iter().filter_map(|e| e.modified.as_ref()).max() {
            if self.newest.as_ref().is_none_or(|n| latest > n) {
                self.newest = Some(latest.clone());
            }
        }
        match &mut self.seen {
            None => {
                let count = ids.len();
                self.seen = Some(ids);
                Notification::Baseline { count }
            }
            Some(seen) => {
                let unseen: Vec<&AtomEntry> =
                    entries.iter().filter(|e| !seen.contains(&e.id)).collect();
                let new_ids: Vec<String> = unseen
                    .iter()
                    .filter(|e| is_recent(e))
                    .map(|e| e.id.clone())
                    .collect();
                let older: Vec<String> = unseen
                    .iter()
                    .filter(|e| !is_recent(e))
                    .map(|e| e.id.clone())
                    .collect();
                seen.extend(older);
                if new_ids.is_empty() {
                    trim_seen(seen);
                    return Notification::None;
                }
                let count = new_ids.len();
                let mails = entries
                    .iter()
                    .filter(|e| new_ids.contains(&e.id))
                    .take(MAX_PREVIEWS)
                    .map(MailPreview::from)
                    .collect();
                if new_ids.len() > self.max_reported {
                    *seen = ids;
                    return Notification::New { count, mails };
                }
                seen.extend(new_ids);
                trim_seen(seen);
                Notification::New { count, mails }
            }
        }
    }
}

fn trim_seen(seen: &mut Vec<String>) {
    if seen.len() > 500 {
        let drop = seen.len() - 500;
        seen.drain(0..drop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, title: &str) -> AtomEntry {
        AtomEntry {
            id: id.into(),
            title: title.into(),
            author: None,
            email: None,
            link: None,
            modified: None,
            summary: None,
        }
    }

    fn new_mail(titles: &[&str]) -> Notification {
        let mails = titles.iter().map(|t| MailPreview::new("", t, "")).collect();
        Notification::New { count: titles.len(), mails }
    }

    #[test]
    fn first_poll_is_baseline_then_only_new() {
        let mut t = NewMailTracker::new(20);
        let a = entry("a", "A");
        let b = entry("b", "B");
        assert_eq!(
            t.observe(&[a.clone()]),
            Notification::Baseline { count: 1 }
        );
        assert_eq!(t.observe(&[a.clone()]), Notification::None);
        assert_eq!(
            t.observe(&[b.clone(), a.clone()]),
            new_mail(&["B"])
        );
        assert_eq!(t.observe(&[b, a]), Notification::None);
    }

    #[test]
    fn older_unread_mail_entering_the_feed_is_not_new() {
        let dated = |id: usize| AtomEntry {
            modified: Some(format!("2026-12-20T00:{id:02}:00Z")),
            ..entry(&format!("id-{id}"), &format!("T{id}"))
        };
        let mut t = NewMailTracker::new(20);
        let feed: Vec<_> = (10..30).rev().map(dated).collect();
        assert_eq!(t.observe(&feed), Notification::Baseline { count: 20 });
        // The newest one was read, so an older unread message takes the free place.
        let feed: Vec<_> = (9..29).rev().map(dated).collect();
        assert_eq!(t.observe(&feed), Notification::None);
        let feed: Vec<_> = (10..29).chain([31]).rev().map(dated).collect();
        assert_eq!(t.observe(&feed), new_mail(&["T31"]));
    }

    #[test]
    fn more_than_20_collapses() {
        let mut t = NewMailTracker::new(20);
        assert_eq!(t.observe(&[]), Notification::Baseline { count: 0 });
        let many: Vec<_> = (0..25).map(|i| entry(&format!("id-{i}"), &format!("T{i}"))).collect();
        match t.observe(&many) {
            Notification::New { count, mails } => {
                assert_eq!(count, 25);
                assert_eq!(mails.len(), MAX_PREVIEWS);
                assert_eq!(mails[0].subject, "T0");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(t.observe(&many), Notification::None);
    }
}
