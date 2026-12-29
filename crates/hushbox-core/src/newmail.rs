use crate::atom::AtomEntry;
use crate::preview::{MailPreview, MAX_PREVIEWS};

/// How many messages the Atom feed lists at most.
const FEED_SIZE: usize = 20;

/// Tracks seen Atom entry ids per account. The first poll establishes a
/// baseline and never notifies. Later polls notify only unseen ids; more than
/// 20 new entries collapse into a single summary count.
#[derive(Debug, Default, Clone)]
pub struct NewMailTracker {
    seen: Option<Vec<String>>,
    /// Oldest `modified` time (UTC, RFC 3339) of the last poll, if that feed
    /// was full. Only then can unread mail have been left out below it.
    floor: Option<String>,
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
            floor: None,
            max_reported: if max_reported == 0 { 20 } else { max_reported },
        }
    }

    pub fn observe(&mut self, entries: &[AtomEntry]) -> Notification {
        let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        // The feed lists only the newest unread messages, so reading one of a
        // full feed pulls an older, never-seen message in. That one is below
        // the oldest entry of the poll before. Anything else is new mail, also
        // when it arrives after a newer one.
        let floor = self.floor.take();
        let is_recent = |e: &AtomEntry| match (&e.modified, &floor) {
            (Some(m), Some(n)) => m >= n,
            _ => true,
        };
        if entries.len() >= FEED_SIZE {
            self.floor = entries.iter().filter_map(|e| e.modified.clone()).min();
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

    /// A mail that was modified in this minute.
    fn dated(id: usize) -> AtomEntry {
        AtomEntry {
            modified: Some(format!("2026-12-20T00:{id:02}:00Z")),
            ..entry(&format!("id-{id}"), &format!("T{id}"))
        }
    }

    #[test]
    fn a_mail_that_arrives_after_a_newer_one_is_new() {
        let mut t = NewMailTracker::new(20);
        assert_eq!(t.observe(&[dated(20), dated(10)]), Notification::Baseline { count: 2 });
        assert_eq!(t.observe(&[dated(20), dated(15), dated(10)]), new_mail(&["T15"]));
        // Also below every mail listed so far: a short feed leaves none out.
        assert_eq!(t.observe(&[dated(20), dated(15), dated(10), dated(5)]), new_mail(&["T5"]));

        // In a full feed, between its oldest and newest entry.
        let mut t = NewMailTracker::new(20);
        let full: Vec<_> = (20..40).rev().map(dated).collect();
        t.observe(&full);
        let mut late = entry("late", "Late");
        late.modified = Some("2026-12-20T00:25:30Z".into());
        let mut feed = full.clone();
        feed.insert(14, late);
        feed.truncate(20);
        assert_eq!(t.observe(&feed), new_mail(&["Late"]));
    }

    #[test]
    fn older_unread_mail_entering_the_feed_is_not_new() {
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
