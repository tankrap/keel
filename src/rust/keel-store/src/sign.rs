//! Ed25519 authorship signing over the vendored `ring` (no new crypto vendor — `ring` is already used
//! for AEAD crypto-shredding), plus SHA-256 for the intent digest. The actor identity IS the Ed25519
//! public key (hex): the same "actor id = pubkey" model the hull server uses, so a signature made here
//! is verifiable there with the same 32-byte key.

use ring::rand::SecureRandom;
use ring::signature::{self, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

/// Lowercase-hex encode.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Decode lowercase/uppercase hex, or `None` if it isn't valid hex of even length.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A fresh 32-byte Ed25519 seed (private key) from the system CSPRNG.
pub fn generate_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut seed).expect("system RNG");
    seed
}

/// The Ed25519 public key (hex) for a 32-byte seed (hex), or `None` if the seed is invalid.
pub fn pubkey_of(seed_hex: &str) -> Option<String> {
    let seed = hex_decode(seed_hex)?;
    let kp = Ed25519KeyPair::from_seed_unchecked(&seed).ok()?;
    Some(hex_encode(kp.public_key().as_ref()))
}

/// Sign `msg` with a 32-byte seed (hex) → signature (hex). `None` if the seed is invalid.
pub fn sign(seed_hex: &str, msg: &[u8]) -> Option<String> {
    let seed = hex_decode(seed_hex)?;
    let kp = Ed25519KeyPair::from_seed_unchecked(&seed).ok()?;
    Some(hex_encode(kp.sign(msg).as_ref()))
}

/// Verify signature `sig_hex` over `msg` for public key `pubkey_hex`. Bad hex / wrong length → false.
pub fn verify(pubkey_hex: &str, msg: &[u8], sig_hex: &str) -> bool {
    let (Some(pk), Some(sig)) = (hex_decode(pubkey_hex), hex_decode(sig_hex)) else {
        return false;
    };
    UnparsedPublicKey::new(&signature::ED25519, pk).verify(msg, &sig).is_ok()
}

/// SHA-256 of `bytes` as lowercase hex — matches the hull server's `intent_sha256`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: &str = "0000000000000000000000000000000000000000000000000000000000000001";

    #[test]
    fn pubkey_is_deterministic_and_valid_length() {
        assert_eq!(pubkey_of(SEED), pubkey_of(SEED));
        assert_eq!(pubkey_of(SEED).unwrap().len(), 64);
        assert!(pubkey_of("not-hex").is_none());
        assert!(pubkey_of("00").is_none()); // wrong length seed
    }

    #[test]
    fn sign_then_verify_round_trips_and_rejects_tampering() {
        let pk = pubkey_of(SEED).unwrap();
        let sig = sign(SEED, b"authored change c1").unwrap();
        assert!(verify(&pk, b"authored change c1", &sig), "a fresh signature verifies");
        assert!(!verify(&pk, b"a different message", &sig), "tampered message fails");
        // a different key can't have produced it
        const OTHER: &str = "0000000000000000000000000000000000000000000000000000000000000002";
        let other_pk = pubkey_of(OTHER).unwrap();
        assert!(!verify(&other_pk, b"authored change c1", &sig), "wrong pubkey fails");
    }

    #[test]
    fn generated_seeds_are_usable_and_distinct() {
        let a = hex_encode(&generate_seed());
        let b = hex_encode(&generate_seed());
        assert_ne!(a, b, "two generated seeds differ");
        let pk = pubkey_of(&a).unwrap();
        let sig = sign(&a, b"m").unwrap();
        assert!(verify(&pk, b"m", &sig));
    }

    #[test]
    fn sha256_matches_known_vector() {
        // sha256("hello") — the same vector the hull server pins.
        assert_eq!(sha256_hex(b"hello"), "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
    }
}
