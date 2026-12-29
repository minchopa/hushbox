use crate::atom::AtomEntry;
use crate::preview::MailPreview;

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

/// A new mail, as far as its notification needs it. Memory only.
#[derive(Clone, PartialEq, Eq)]
pub struct NewMail {
    /// Gmail's id of the message; empty if the feed had none.
    pub id: String,
    /// Address of the sender as the feed gave it, to compare with `mute`.
    pub address: String,
    pub preview: MailPreview,
}

/// Keeps mail out of logs.
impl std::fmt::Debug for NewMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NewMail")
    }
}

impl From<&AtomEntry> for NewMail {
    fn from(entry: &AtomEntry) -> Self {
        Self {
            id: entry.link.as_deref().and_then(crate::inbox::message_id).unwrap_or_default(),
            address: entry.email.clone().unwrap_or_default(),
            preview: MailPreview::from(entry),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Notification {
    Baseline { count: usize },
    None,
    /// The new mails, newest first.
    New { mails: Vec<NewMail> },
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
            (Some(m), Some(n)) => m > n,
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
                let mails = entries.iter().filter(|e| new_ids.contains(&e.id)).map(NewMail::from).collect();
                if new_ids.len() > self.max_reported {
                    *seen = ids;
                    return Notification::New { mails };
                }
                seen.extend(new_ids);
                trim_seen(seen);
                Notification::New { mails }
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
        let mails = titles
            .iter()
            .map(|t| NewMail { id: String::new(), address: String::new(), preview: MailPreview::new("", t, "") })
            .collect();
        Notification::New { mails }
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
    fn a_mail_of_the_second_at_the_floor_of_a_full_feed_is_not_new() {
        let mut t = NewMailTracker::new(20);
        let full: Vec<_> = (20..40).rev().map(dated).collect();
        t.observe(&full);
        // Reading one mail pulls in an older one of the same second as the
        // oldest that was listed.
        let mut pulled = dated(20);
        pulled.id = "older".into();
        let mut feed = full[1..].to_vec();
        feed.push(pulled);
        assert_eq!(t.observe(&feed), Notification::None);
        // One second later is new.
        let mut late = dated(20);
        late.id = "late".into();
        late.title = "Late".into();
        late.modified = Some("2026-12-20T00:20:01Z".into());
        feed.insert(18, late);
        feed.truncate(20);
        assert_eq!(t.observe(&feed), new_mail(&["Late"]));
    }

    #[test]
    fn a_new_mail_carries_its_id_and_sender_and_is_never_logged() {
        let mut t = NewMailTracker::new(20);
        t.observe(&[]);
        let mut mail = entry("a", "secret");
        mail.email = Some("News@Shop.example".into());
        mail.link = Some("https://mail.google.com/mail?account_id=x&message_id=18f0a&view=conv".into());
        match t.observe(&[mail]) {
            Notification::New { mails } => {
                assert_eq!((mails[0].id.as_str(), mails[0].address.as_str()), ("18f0a", "News@Shop.example"));
                assert_eq!(format!("{mails:?}"), "[NewMail]");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn more_than_20_collapses() {
        let mut t = NewMailTracker::new(20);
        assert_eq!(t.observe(&[]), Notification::Baseline { count: 0 });
        let many: Vec<_> = (0..25).map(|i| entry(&format!("id-{i}"), &format!("T{i}"))).collect();
        match t.observe(&many) {
            Notification::New { mails } => {
                assert_eq!(mails.len(), 25);
                assert_eq!(mails[0].preview.subject, "T0");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(t.observe(&many), Notification::None);
    }
}
