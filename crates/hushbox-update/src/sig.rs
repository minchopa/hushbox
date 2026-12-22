use minisign_verify::{PublicKey, Signature};

/// Production minisign public key: the second line of `minisign.pub` (Ed25519,
/// starts with `RW`). It is empty until the release key exists. With an empty
/// or malformed key the updater never installs anything by itself: it stays in
/// manual mode and only opens the release page (see README, "Releasing").
pub const PRODUCTION_PUBKEY: &str = "RWTDXEV54G5/Z9ExaBBGFOf5dfdtTOkHGF4iE/ccCtl2VHAaXFVyz5N+";

/// A usable public key. Downloading needs one, so there is no way to reach the
/// install step without a signature check.
#[derive(Debug, Clone)]
pub struct TrustedKey(PublicKey);

impl TrustedKey {
    pub fn parse(base64: &str) -> Result<Self, String> {
        if base64.is_empty() {
            return Err("no update public key in this build".into());
        }
        // "Ed" + key id in base64. SLH-DSA (minisign 2) keys start with "U0".
        if !base64.starts_with("RW") {
            return Err("update public key is not an Ed25519 minisign key".into());
        }
        PublicKey::from_base64(base64)
            .map(Self)
            .map_err(|e| format!("update public key: {e}"))
    }

    pub fn production() -> Result<Self, String> {
        Self::parse(PRODUCTION_PUBKEY)
    }

    /// Checks `signature` (the text of a `.minisig` file) over `data`. Only
    /// prehashed signatures, the minisign default since 0.10, are accepted.
    pub fn verify(&self, data: &[u8], signature: &[u8]) -> Result<(), String> {
        let text = std::str::from_utf8(signature).map_err(|_| "signature is not text")?;
        let signature = Signature::decode(text).map_err(|e| format!("signature: {e}"))?;
        self.0
            .verify(data, &signature, false)
            .map_err(|e| format!("signature: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minisign::KeyPair;

    fn sign(pair: &KeyPair, data: &[u8]) -> Vec<u8> {
        minisign::sign(None, &pair.sk, data, Some("test"), None)
            .unwrap()
            .into_string()
            .into_bytes()
    }

    #[test]
    fn accepts_a_valid_signature_only() {
        let pair = KeyPair::generate_unencrypted_keypair().unwrap();
        let other = KeyPair::generate_unencrypted_keypair().unwrap();
        let key = TrustedKey::parse(&pair.pk.to_base64()).unwrap();
        let sig = sign(&pair, b"sums");
        key.verify(b"sums", &sig).unwrap();

        assert!(key.verify(b"sumz", &sig).is_err());
        assert!(key.verify(b"", &sig).is_err());
        assert!(key.verify(b"sums", &sign(&other, b"sums")).is_err());
        assert!(key.verify(b"sums", b"").is_err());
        assert!(key.verify(b"sums", b"untrusted comment: x\nAAAA\n").is_err());
        assert!(key.verify(b"sums", &[0xff, 0xfe]).is_err());
        // The trusted comment is signed too.
        let text = String::from_utf8(sig).unwrap();
        let forged = text.replace("trusted comment: test", "trusted comment: evil");
        assert_ne!(text, forged);
        assert!(key.verify(b"sums", forged.as_bytes()).is_err());
    }

    #[test]
    fn unusable_keys_are_rejected() {
        let good = KeyPair::generate_unencrypted_keypair().unwrap().pk.to_base64();
        assert!(TrustedKey::parse(&good).is_ok());
        for bad in [
            "",
            " ",
            "RW",
            "not a key",
            &good[..good.len() - 4],
            &format!("untrusted comment: minisign public key\n{good}"),
            // Public SLH-DSA key of the minisign project (minisign 2 format).
            "U0ydTozIP3s57PgrY/1q9ZDA1h28+6Yg2Omth5KCXI18cSA/YcLZe3ks",
        ] {
            assert!(TrustedKey::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn production_key_is_empty_or_valid() {
        assert_eq!(TrustedKey::production().is_ok(), !PRODUCTION_PUBKEY.is_empty());
    }
}
