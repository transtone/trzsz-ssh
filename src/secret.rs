//! Encoding secrets the way Go's `tssh` does (`config.go:encodeSecret`).
//!
//! Go wraps an AES-256-GCM result with a **hard-coded** key — it hides a value
//! from a casual look at `~/.ssh/password`, it is not real protection (the key
//! name says as much). The wire format is `hex(nonce || ciphertext || tag)`, 12
//! byte nonce, which `aes-gcm` produces by default, so values written by one
//! implementation can be read by the other.
//!
//! Used by `--enc-secret` and by the `enc<Key>` lookups (`encPassword`,
//! `ExpectSendPass<i>`).

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Result, anyhow};

/// Go `secretEncodeKey`, byte for byte.
const SECRET_ENCODE_KEY: &[u8; 32] = b"THE_UNSAFE_KEY_FOR_ENCODING_ONLY";

fn cipher() -> Result<Aes256Gcm> {
    Aes256Gcm::new_from_slice(SECRET_ENCODE_KEY).map_err(|_| anyhow!("bad secret key"))
}

/// Encrypts `secret` into the hex string Go's configuration expects.
pub fn encode(secret: &[u8]) -> Result<String> {
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = cipher()?
        .encrypt(&nonce, secret)
        .map_err(|_| anyhow!("encrypt the secret failed"))?;
    let mut out = String::with_capacity((nonce.len() + ciphertext.len()) * 2);
    for byte in nonce.iter().chain(ciphertext.iter()) {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(out)
}

/// Decrypts a value produced by [`encode`] (or by Go).
pub fn decode(encoded: &str) -> Result<String> {
    let bytes = decode_hex(encoded.trim())?;
    let nonce_size = 12;
    if bytes.len() < nonce_size {
        return Err(anyhow!("the encoded secret is too short"));
    }
    let (nonce, ciphertext) = bytes.split_at(nonce_size);
    let plain = cipher()?
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| anyhow!("decrypt the secret failed"))?;
    String::from_utf8(plain).map_err(|e| anyhow!("the secret is not UTF-8: {e}"))
}

/// True when the value looks like something [`decode`] produced: even length,
/// only hex digits, long enough for a nonce plus a tag.
pub fn looks_encoded(value: &str) -> bool {
    let value = value.trim();
    value.len() >= 32
        && value.len().is_multiple_of(2)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn decode_hex(text: &str) -> Result<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return Err(anyhow!("the encoded secret has an odd length"));
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = hex_digit(pair[0])?;
        let lo = hex_digit(pair[1])?;
        out.push(hi << 4 | lo);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        other => Err(anyhow!("'{}' is not a hex digit", other as char)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_round_trips() {
        let encoded = encode(b"hunter2").expect("encode");
        assert!(looks_encoded(&encoded), "{encoded}");
        assert_eq!(decode(&encoded).expect("decode"), "hunter2");
    }

    #[test]
    fn every_encoding_uses_a_fresh_nonce() {
        let first = encode(b"same").expect("encode");
        let second = encode(b"same").expect("encode");
        assert_ne!(first, second);
        assert_eq!(decode(&first).unwrap(), decode(&second).unwrap());
    }

    #[test]
    fn broken_values_are_rejected() {
        assert!(decode("").is_err());
        assert!(decode("abcd").is_err());
        assert!(decode("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_err());
        // Right shape, wrong contents: the tag check fails.
        assert!(decode("00112233445566778899aabbccddeeff00112233").is_err());
    }

    #[test]
    fn hex_detection_is_strict() {
        assert!(looks_encoded(&encode(b"x").unwrap()));
        assert!(!looks_encoded("not hex at all"));
        assert!(!looks_encoded("abc"));
    }
}
