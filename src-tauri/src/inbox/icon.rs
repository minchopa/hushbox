//! Line icons, drawn the same on every system: a symbol font may be missing,
//! and a picture would not be sharp at every scale. All have one line width
//! and take the colour of the text beside them.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Inbox,
    Person,
    Search,
    Refresh,
    Sliders,
    External,
    Reply,
    Close,
    Down,
    Check,
    Offline,
    Wait,
}

/// Places are on a square of this size, and so are the pixels at 100 %.
pub const SIZE: f32 = 20.0;
/// Width of the lines on that square.
pub const LINE: f32 = 1.5;

pub type Line = Vec<(f32, f32)>;

/// An arc as a line. Angles are in degrees, clockwise from the right.
fn arc(x: f32, y: f32, radius: f32, from: f32, sweep: f32) -> Line {
    let steps = (sweep.abs() / 6.0).ceil().max(1.0) as u32;
    (0..=steps)
        .map(|step| {
            let angle = (from + sweep * step as f32 / steps as f32).to_radians();
            (x + radius * angle.cos(), y + radius * angle.sin())
        })
        .collect()
}

/// Lines through these points, with corners of this radius.
fn bent(points: &[(f32, f32)], radius: f32) -> Line {
    let mut line = vec![points[0]];
    for at in points.windows(3) {
        let (a, b, c) = (at[0], at[1], at[2]);
        let toward = |p: (f32, f32)| {
            let (x, y) = (p.0 - b.0, p.1 - b.1);
            let length = x.hypot(y);
            let part = radius.min(length / 2.0) / length;
            (b.0 + x * part, b.1 + y * part)
        };
        let (from, to) = (toward(a), toward(c));
        line.extend((0..=6).map(|step| {
            let t = step as f32 / 6.0;
            let mix = |a: f32, b: f32, c: f32| (1.0 - t) * (1.0 - t) * a + 2.0 * t * (1.0 - t) * b + t * t * c;
            (mix(from.0, b.0, to.0), mix(from.1, b.1, to.1))
        }));
    }
    line.push(points[points.len() - 1]);
    line
}

impl Icon {
    /// The strokes. They are not filled.
    pub fn lines(self) -> Vec<Line> {
        match self {
            Icon::Inbox => vec![
                // It starts in the middle of a side, so that all corners are round.
                bent(
                    &[(10.0, 16.25), (2.75, 16.25), (2.75, 10.75), (5.5, 3.75), (14.5, 3.75), (17.25, 10.75), (17.25, 16.25), (10.0, 16.25)],
                    1.8,
                ),
                bent(&[(2.75, 10.75), (6.75, 10.75), (8.0, 13.0), (12.0, 13.0), (13.25, 10.75), (17.25, 10.75)], 0.6),
            ],
            Icon::Person => vec![arc(10.0, 6.75, 3.25, 0.0, 360.0), arc(10.0, 17.25, 6.25, 180.0, 180.0)],
            Icon::Search => vec![arc(9.0, 9.0, 5.75, 0.0, 360.0), vec![(13.25, 13.25), (17.0, 17.0)]],
            Icon::Refresh => vec![arc(10.0, 10.0, 6.25, -25.0, -300.0), vec![(16.25, 3.25), (16.25, 7.25), (12.25, 7.25)]],
            Icon::Sliders => vec![
                vec![(2.75, 6.25), (9.5, 6.25)],
                arc(11.75, 6.25, 2.25, 0.0, 360.0),
                vec![(14.0, 6.25), (17.25, 6.25)],
                vec![(2.75, 13.75), (6.0, 13.75)],
                arc(8.25, 13.75, 2.25, 0.0, 360.0),
                vec![(10.5, 13.75), (17.25, 13.75)],
            ],
            Icon::External => vec![
                bent(&[(8.75, 4.25), (3.75, 4.25), (3.75, 16.25), (15.75, 16.25), (15.75, 11.25)], 1.8),
                vec![(12.0, 3.25), (16.75, 3.25), (16.75, 8.0)],
                vec![(16.75, 3.25), (9.5, 10.5)],
            ],
            Icon::Reply => vec![
                vec![(7.25, 4.75), (3.0, 9.0), (7.25, 13.25)],
                [vec![(3.0, 9.0), (12.0, 9.0)], arc(12.0, 14.0, 5.0, -90.0, 90.0), vec![(17.0, 15.75)]].concat(),
            ],
            Icon::Close => vec![vec![(5.25, 5.25), (14.75, 14.75)], vec![(14.75, 5.25), (5.25, 14.75)]],
            Icon::Down => vec![vec![(5.75, 8.0), (10.0, 12.25), (14.25, 8.0)]],
            Icon::Check => vec![vec![(4.0, 10.5), (8.25, 14.75), (16.0, 5.75)]],
            Icon::Offline => vec![
                arc(10.0, 15.25, 10.0, -135.0, 90.0),
                arc(10.0, 15.25, 5.75, -135.0, 90.0),
                vec![(10.0, 15.2), (10.0, 15.3)],
                vec![(3.5, 3.5), (16.5, 16.5)],
            ],
            Icon::Wait => vec![arc(10.0, 10.0, 7.25, 0.0, 360.0), vec![(10.0, 5.75), (10.0, 10.0), (13.0, 11.75)]],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Icon::*, LINE, SIZE};

    #[test]
    fn icons_stay_inside_their_square() {
        let fits = |place: &f32| (LINE / 2.0..=SIZE - LINE / 2.0).contains(place);
        for icon in [Inbox, Person, Search, Refresh, Sliders, External, Reply, Close, Down, Check, Offline, Wait] {
            for line in icon.lines() {
                assert!(line.len() > 1, "{icon:?}");
                assert!(line.iter().all(|(x, y)| fits(x) && fits(y)), "{icon:?}");
            }
        }
    }
}
