use std::collections::BTreeMap;

pub type Sha256Hash = [u8; 32];

/// A parsed `SHA256SUMS` file. Anything unexpected rejects the whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sums {
    entries: BTreeMap<String, Sha256Hash>,
}

impl Sums {
    /// Each line must be 64 lowercase hex digits, two spaces and a plain file
    /// name, the `sha256sum` text format.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        let body = text.strip_suffix('\n').unwrap_or(text);
        for (i, line) in body.split('\n').enumerate() {
            let bad = |what: &str| format!("SHA256SUMS line {}: {what}", i + 1);
            let (hex, name) = line.split_once("  ").ok_or_else(|| bad("format"))?;
            let hash = parse_hash(hex).ok_or_else(|| bad("hash"))?;
            if !is_plain_name(name) {
                return Err(bad("file name"));
            }
            if entries.insert(name.to_string(), hash).is_some() {
                return Err(bad("duplicate file name"));
            }
        }
        Ok(Self { entries })
    }

    pub fn get(&self, name: &str) -> Result<Sha256Hash, String> {
        self.entries
            .get(name)
            .copied()
            .ok_or_else(|| format!("SHA256SUMS has no entry for {name}"))
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

fn parse_hash(hex: &str) -> Option<Sha256Hash> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *slot = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}

/// Letters, digits, `.`, `_` and `-`, not starting with a dot: no path
/// separators, drive letters or control characters.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn parses_a_normal_file() {
        let sums = Sums::parse(&format!("{H}  a-0.2.0\n{}  b.exe\n", "0".repeat(64))).unwrap();
        assert_eq!(sums.get("a-0.2.0").unwrap()[0], 0xe3);
        assert_eq!(sums.get("a-0.2.0").unwrap()[31], 0x55);
        assert_eq!(sums.get("b.exe").unwrap(), [0; 32]);
        assert_eq!(sums.names().count(), 2);
    }

    #[test]
    fn missing_entry_is_an_error() {
        let sums = Sums::parse(&format!("{H}  a-0.2.0\n")).unwrap();
        assert!(sums.get("a-0.3.0").is_err());
    }

    #[test]
    fn rejects_malformed_files() {
        let short = &H[1..];
        for bad in [
            String::new(),
            "\n".into(),
            format!("{short}  a\n"),
            format!("{H}0  a\n"),
            format!("{}  a\n", H.to_uppercase()),
            format!("{}  a\n", "g".repeat(64)),
            format!("{H} a\n"),
            format!("{H} *a\n"),
            format!("{H}   a\n"),
            format!("{H}  \n"),
            format!("{H}  a b\n"),
            format!("{H}  ../a\n"),
            format!("{H}  dir/a\n"),
            format!("{H}  dir\\a\n"),
            format!("{H}  C:a\n"),
            format!("{H}  .hidden\n"),
            format!("{H}  a\r\n"),
            format!("{H}  a\n\n"),
            format!("{H}  a\n{H}  a\n"),
            format!("{H}  a\nnot a line\n"),
        ] {
            assert!(Sums::parse(&bad).is_err(), "{bad:?}");
        }
    }
}
