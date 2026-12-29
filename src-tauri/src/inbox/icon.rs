//! Line icons, drawn the same on every system: a symbol font may be missing,
//! and a picture would not be sharp at every scale.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Inbox,
    Person,
    Search,
    Refresh,
    Gear,
    External,
    Reply,
    Close,
    Down,
    Check,
    Alert,
    Wait,
}

/// Places are on a square of 24 by 24.
pub type Line = Vec<(f32, f32)>;

/// An arc as a line. Angles are in degrees, clockwise from the right.
fn arc(x: f32, y: f32, radius: f32, from: f32, sweep: f32) -> Line {
    let steps = (sweep.abs() / 10.0).ceil().max(1.0) as u32;
    (0..=steps)
        .map(|step| {
            let angle = (from + sweep * step as f32 / steps as f32).to_radians();
            (x + radius * angle.cos(), y + radius * angle.sin())
        })
        .collect()
}

fn gear() -> Line {
    // Four corners for each of eight teeth, and the first again.
    (0..=32)
        .map(|corner| {
            let turn = (corner / 4) as f32 * 45.0 + [-14.0f32, -8.0, 8.0, 14.0][corner % 4];
            let radius = if matches!(corner % 4, 1 | 2) { 9.6 } else { 7.2 };
            (12.0 + radius * turn.to_radians().cos(), 12.0 + radius * turn.to_radians().sin())
        })
        .collect()
}

impl Icon {
    /// The strokes. They are not filled.
    pub fn lines(self) -> Vec<Line> {
        match self {
            Icon::Inbox => vec![
                vec![(3.0, 13.0), (6.2, 5.0), (17.8, 5.0), (21.0, 13.0), (21.0, 19.0), (3.0, 19.0), (3.0, 13.0)],
                vec![(3.0, 13.0), (8.0, 13.0), (9.5, 15.8), (14.5, 15.8), (16.0, 13.0), (21.0, 13.0)],
            ],
            Icon::Person => vec![arc(12.0, 12.0, 9.2, 0.0, 360.0), arc(12.0, 10.0, 3.2, 0.0, 360.0), arc(12.0, 20.0, 6.2, 200.0, 140.0)],
            Icon::Search => vec![arc(10.5, 10.5, 6.5, 0.0, 360.0), vec![(15.3, 15.3), (20.0, 20.0)]],
            Icon::Refresh => vec![arc(12.0, 12.0, 7.5, -20.0, -290.0), vec![(19.6, 4.6), (19.2, 9.6), (14.3, 9.0)]],
            Icon::Gear => vec![gear(), arc(12.0, 12.0, 3.0, 0.0, 360.0)],
            Icon::External => vec![
                vec![(10.5, 5.0), (5.0, 5.0), (5.0, 19.0), (19.0, 19.0), (19.0, 13.5)],
                vec![(14.0, 4.5), (19.5, 4.5), (19.5, 10.0)],
                vec![(19.5, 4.5), (11.5, 12.5)],
            ],
            Icon::Reply => vec![
                vec![(9.0, 5.5), (4.0, 10.5), (9.0, 15.5)],
                [vec![(4.0, 10.5), (14.5, 10.5)], arc(14.5, 16.0, 5.5, -90.0, 90.0), vec![(20.0, 18.5)]].concat(),
            ],
            Icon::Close => vec![vec![(6.0, 6.0), (18.0, 18.0)], vec![(18.0, 6.0), (6.0, 18.0)]],
            Icon::Down => vec![vec![(6.5, 9.5), (12.0, 15.0), (17.5, 9.5)]],
            Icon::Check => vec![vec![(5.0, 12.5), (10.0, 17.5), (19.5, 7.0)]],
            Icon::Alert => vec![vec![(12.0, 5.0), (12.0, 13.5)], vec![(12.0, 18.2), (12.0, 18.6)]],
            Icon::Wait => vec![arc(12.0, 12.0, 8.5, 0.0, 360.0), vec![(12.0, 7.0), (12.0, 12.0), (15.5, 14.0)]],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Icon::*;

    #[test]
    fn icons_stay_inside_their_square() {
        for icon in [Inbox, Person, Search, Refresh, Gear, External, Reply, Close, Down, Check, Alert, Wait] {
            for line in icon.lines() {
                assert!(line.len() > 1, "{icon:?}");
                assert!(line.iter().all(|(x, y)| (2.0..=22.0).contains(x) && (2.0..=22.0).contains(y)), "{icon:?}");
            }
        }
    }
}
