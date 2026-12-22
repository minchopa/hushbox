use crate::atom::AtomEntry;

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
    New(Vec<String>),
    NewAtLeast { count: usize, preview: Vec<String> },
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
                let titles: Vec<String> = entries
                    .iter()
                    .filter(|e| new_ids.contains(&e.id))
                    .map(|e| e.title.clone())
                    .collect();
                if new_ids.len() > self.max_reported {
                    *seen = ids;
                    return Notification::NewAtLeast {
                        count: new_ids.len(),
                        preview: titles.into_iter().take(3).collect(),
                    };
                }
                seen.extend(new_ids.iter().cloned());
                trim_seen(seen);
                Notification::New(titles)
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
            link: None,
            modified: None,
            summary: None,
        }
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
            Notification::New(vec!["B".to_string()])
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
        assert_eq!(t.observe(&feed), Notification::New(vec!["T31".to_string()]));
    }

    #[test]
    fn more_than_20_collapses() {
        let mut t = NewMailTracker::new(20);
        assert_eq!(t.observe(&[]), Notification::Baseline { count: 0 });
        let many: Vec<_> = (0..25).map(|i| entry(&format!("id-{i}"), &format!("T{i}"))).collect();
        match t.observe(&many) {
            Notification::NewAtLeast { count, preview } => {
                assert_eq!(count, 25);
                assert_eq!(preview.len(), 3);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(t.observe(&many), Notification::None);
    }
}
