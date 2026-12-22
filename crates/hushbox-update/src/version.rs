use std::fmt;

/// A plain `major.minor.patch` version. Pre-release and build suffixes are
/// rejected: the updater never offers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self { major, minor, patch }
    }

    /// Parses `1.2.3`. Leading zeros are rejected as well, so that formatting
    /// the result always gives the same text back (it names the assets).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(parse_number);
        let version = Self::new(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    /// Parses a release tag, `v1.2.3`.
    pub fn parse_tag(tag: &str) -> Option<Self> {
        Self::parse(tag.strip_prefix('v')?)
    }

    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

fn parse_number(text: &str) -> Option<u32> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strict_tags_only() {
        assert_eq!(Version::parse_tag("v0.2.0"), Some(Version::new(0, 2, 0)));
        assert_eq!(Version::parse_tag("v10.20.30"), Some(Version::new(10, 20, 30)));
        for bad in [
            "0.2.0", "V0.2.0", "vv0.2.0", "v0.2", "v0.2.0.1", "v0.2.0-rc1", "v0.2.0+b1", "v-1.2.0",
            "v0.-2.0", "v+1.2.0", "v0.2.", "v..", "v", "", " v0.2.0", "v0.2.0 ", "v0.2.0\n",
            "v01.2.0", "v0.2.00", "v4294967296.0.0", "v99999999999999999999.0.0", "v0.2.x",
            "v0.2.٣", "v0.2.0/../../x",
        ] {
            assert_eq!(Version::parse_tag(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn compares_numerically() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert!(v("0.2.1") > v("0.2.0"));
        assert!(v("0.2.0") < v("0.2.1"));
        assert_eq!(v("0.2.0"), v("0.2.0"));
    }

    #[test]
    fn formats_back() {
        let v = Version::parse_tag("v1.2.3").unwrap();
        assert_eq!(v.to_string(), "1.2.3");
        assert_eq!(v.tag(), "v1.2.3");
    }
}
