//! Sums for what the Windows list window draws and moves itself: the thin
//! scroll bars and the word under a double click. No toolkit, so tests run
//! everywhere.

/// A list with rows of one height, scrolled by whole rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bar {
    pub top: i32,
    pub count: i32,
    pub row: i32,
    /// Height of the list, which is also the length of the bar.
    pub height: i32,
}

impl Bar {
    /// The first row when the list is at its end.
    pub fn last_top(&self) -> i32 {
        if self.row <= 0 { 0 } else { (self.count - self.height / self.row).max(0) }
    }

    /// Start and length of the thumb. None: everything fits.
    pub fn thumb(&self, shortest: i32) -> Option<(i32, i32)> {
        let last = self.last_top();
        if last == 0 || self.height <= shortest {
            return None;
        }
        let whole = i64::from(self.count) * i64::from(self.row);
        let length = ((i64::from(self.height) * i64::from(self.height) / whole) as i32).clamp(shortest, self.height);
        let room = i64::from(self.height - length);
        Some(((room * i64::from(self.top.clamp(0, last)) / i64::from(last)) as i32, length))
    }

    /// The first row when the thumb starts at `start`.
    pub fn top_at(&self, start: i32, shortest: i32) -> i32 {
        let Some((_, length)) = self.thumb(shortest) else { return 0 };
        let room = i64::from((self.height - length).max(1));
        let last = i64::from(self.last_top());
        ((i64::from(start) * last + room / 2).div_euclid(room)).clamp(0, last) as i32
    }
}

/// The word around a place, for a double click.
pub fn word(text: &[u16], at: usize) -> (usize, usize) {
    let part = |unit: &u16| char::from_u32((*unit).into()).is_none_or(char::is_alphanumeric);
    let at = at.min(text.len());
    let from = text[..at].iter().rposition(|unit| !part(unit)).map_or(0, |place| place + 1);
    let to = text[at..].iter().position(|unit| !part(unit)).map_or(text.len(), |place| at + place);
    (from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumb_shows_the_place() {
        let bar = |top| Bar { top, count: 40, row: 80, height: 600 };
        assert_eq!(bar(0).last_top(), 33);
        assert_eq!(bar(0).thumb(32), Some((0, 112)));
        assert_eq!(bar(33).thumb(32), Some((488, 112)));
        assert_eq!(bar(900).thumb(32), Some((488, 112)));
        for top in 0..=33 {
            let (start, _) = bar(top).thumb(32).unwrap();
            assert!((bar(0).top_at(start, 32) - top).abs() <= 1);
        }
        assert_eq!((bar(0).top_at(-50, 32), bar(0).top_at(9999, 32)), (0, 33));
        assert_eq!(Bar { top: 0, count: 7, row: 80, height: 600 }.thumb(32), None);
        assert_eq!(Bar::default().thumb(32), None);
        assert_eq!(Bar { top: 3, count: i32::MAX, row: 255, height: 20 }.thumb(32), None);
        assert_eq!(Bar { top: 0, count: i32::MAX, row: 255, height: 600 }.thumb(32), Some((0, 32)));
    }

    #[test]
    fn a_word_ends_at_a_space() {
        let text: Vec<u16> = "회의 자료, 끝".encode_utf16().collect();
        assert_eq!([word(&text, 1), word(&text, 4), word(&text, 5), word(&text, 99)], [(0, 2), (3, 5), (3, 5), (7, 8)]);
        assert_eq!(word(&[], 3), (0, 0));
    }
}
