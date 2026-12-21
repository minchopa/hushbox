use crate::atom::AtomEntry;

/// Tracks seen Atom entry ids per account. The first poll establishes a
/// baseline and never notifies. Later polls notify only unseen ids; more than
/// 20 new entries collapse into a single summary count.
#[derive(Debug, Default, Clone)]
pub struct NewMailTracker {
    seen: Option<Vec<String>>,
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
            max_reported: if max_reported == 0 { 20 } else { max_reported },
        }
    }

    pub fn observe(&mut self, entries: &[AtomEntry]) -> Notification {
        let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        match &mut self.seen {
            None => {
                let count = ids.len();
                self.seen = Some(ids);
                Notification::Baseline { count }
            }
            Some(seen) => {
                let new_ids: Vec<String> = ids
                    .iter()
                    .filter(|id| !seen.contains(id))
                    .cloned()
                    .collect();
                if new_ids.is_empty() {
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
                if seen.len() > 500 {
                    let drop = seen.len() - 500;
                    seen.drain(0..drop);
                }
                Notification::New(titles)
            }
        }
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
