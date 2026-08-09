//! Authorship provenance for keel changes: a repo-INDEPENDENT Ed25519 attestation that a given actor
//! authored a change. Authorship is a property of (actor, change, intent) — not of any host repo the
//! change is later pushed to, and the same change may be pushed to several — so the signed claim omits
//! the repo. A host (e.g. hull) verifies this signature to establish authorship, then applies its own
//! repo-authority check separately.
//!
//! The signature lives OUT-OF-BAND in the aux side-store (namespace `prov`, keyed by the change's
//! 32-byte id): a signature can't live inside the object it signs, because that would change the id.
//! The signed form is a flat, domain-separated string so it's stable across languages.

use crate::object::{Object, ObjectId};
use crate::sign;
use crate::store::{Result, Store};

/// aux namespace for provenance blobs, keyed by the change id's 32 raw bytes.
const NS: &str = "prov";

/// The exact bytes the actor signs. Flat + domain-separated (`keel-provenance:v1`), repo-independent.
/// `intent` is folded to its SHA-256 so arbitrary text can't break the line structure.
pub fn signing_bytes(change_hex: &str, actor_hex: &str, intent: &str, ts: u64) -> String {
    format!(
        "keel-provenance:v1\nchange={}\nactor={}\nintent_sha256={}\nts={}",
        change_hex,
        actor_hex,
        sign::sha256_hex(intent.as_bytes()),
        ts
    )
}

/// The outcome of [`sign_change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignOutcome {
    /// Newly stored our attestation; carries our actor (pubkey hex).
    Signed(String),
    /// A record already existed and was kept (put-if-absent — an attestation can't be silently
    /// overwritten or censored by a later signer). Carries the EXISTING record's claimed actor.
    AlreadySigned(String),
    /// The change couldn't be read (nothing to attest).
    ChangeMissing,
    /// The seed was not a valid key.
    BadKey,
}

/// The result of verifying a change's stored provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The actor (Ed25519 pubkey hex) the claim NAMES. This is claimed, not proven, until
    /// [`signature_valid`](Self::signature_valid) — read it only when [`ok`](Self::ok) holds.
    pub actor: String,
    /// The Ed25519 signature checks out for `actor` over the signed claim.
    pub signature_valid: bool,
    /// The signed intent digest matches the change's ACTUAL current intent (so the attestation is bound
    /// to this specific change's content, not liftable onto a different-intent change).
    pub intent_matches: bool,
    pub ts: u64,
}

impl Verified {
    /// A provenance record is trustworthy only if the signature is valid AND it's bound to this change.
    pub fn ok(&self) -> bool {
        self.signature_valid && self.intent_matches
    }
}

/// The claimed `actor=` field of a stored blob (untrusted until verified).
fn claimed_actor(blob: &[u8]) -> String {
    String::from_utf8_lossy(blob).lines().find_map(|l| l.strip_prefix("actor=")).unwrap_or("").to_string()
}

/// Sign authorship of change `change_id` with the 32-byte seed (hex) and store it in the aux side-store.
/// Binds to the change's real intent + timestamp (read from the store), so the signature covers what the
/// change actually is. PUT-IF-ABSENT: an existing attestation is never overwritten (a later signer can't
/// silently replace or censor an earlier one); re-signing your own change collapses to a no-op.
pub fn sign_change(store: &Store, change_id: &ObjectId, seed_hex: &str) -> Result<SignOutcome> {
    let Some(Object::Change(c)) = store.get(change_id)? else { return Ok(SignOutcome::ChangeMissing) };
    let Some(actor) = sign::pubkey_of(seed_hex) else { return Ok(SignOutcome::BadKey) };
    let msg = signing_bytes(&change_id.to_hex(), &actor, &c.intent, c.timestamp);
    let Some(sig) = sign::sign(seed_hex, msg.as_bytes()) else { return Ok(SignOutcome::BadKey) };
    let blob = format!("{msg}\nsig={sig}");
    let (stored, inserted) = store.aux_get_or_insert(NS, &change_id.0, &|| Ok(blob.clone().into_bytes()))?;
    Ok(if inserted { SignOutcome::Signed(actor) } else { SignOutcome::AlreadySigned(claimed_actor(&stored)) })
}

/// Verify the provenance stored for `change_id`. `None` if none is stored. Trust requires
/// [`Verified::ok`] (signature valid AND bound to this change's current intent AND the signed `change`
/// field matches — a blob can't be lifted from another change).
pub fn verify_change(store: &Store, change_id: &ObjectId) -> Result<Option<Verified>> {
    let Some(raw) = store.aux_get(NS, &change_id.0)? else { return Ok(None) };
    let blob = String::from_utf8(raw).unwrap_or_default();
    // The blob is `<signed message>\nsig=<hex>`; split the trailing sig line off the signed bytes.
    let Some(idx) = blob.rfind("\nsig=") else { return Ok(None) };
    let msg = &blob[..idx];
    let sig = &blob[idx + "\nsig=".len()..];
    let field = |k: &str| msg.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("");
    let actor = field("actor=").to_string();
    let signed_change = field("change=");
    let signed_intent = field("intent_sha256=");
    let ts: u64 = field("ts=").parse().unwrap_or(0);
    // The signature must verify AND the signed change id must be THIS change (a blob stored under one
    // key but signing another id is not trusted).
    let signature_valid = signed_change == change_id.to_hex() && sign::verify(&actor, msg.as_bytes(), sig);
    let intent_matches = match store.get(change_id)? {
        Some(Object::Change(c)) => sign::sha256_hex(c.intent.as_bytes()) == signed_intent,
        _ => false,
    };
    Ok(Some(Verified { actor, signature_valid, intent_matches, ts }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::Change;
    use crate::store::Store;
    use crate::testutil::TmpDir;
    use crate::Verification;

    const SEED: &str = "0000000000000000000000000000000000000000000000000000000000000001";

    fn commit(store: &Store, intent: &str) -> ObjectId {
        store
            .put(&Object::Change(Change {
                parents: vec![],
                tree: ObjectId([0; 32]),
                session: None,
                intent: intent.into(),
                author: "local".into(),
                timestamp: 42,
                verification: Verification::Unverified,
            }))
            .unwrap()
    }

    const SEED2: &str = "0000000000000000000000000000000000000000000000000000000000000002";

    #[test]
    fn sign_then_verify_round_trip() {
        let d = TmpDir::new();
        let store = Store::open(&d.0).unwrap();
        let id = commit(&store, "add the widget");
        // nothing signed yet
        assert!(verify_change(&store, &id).unwrap().is_none());
        let actor = match sign_change(&store, &id, SEED).unwrap() {
            SignOutcome::Signed(a) => a,
            other => panic!("expected Signed, got {other:?}"),
        };
        assert_eq!(actor, sign::pubkey_of(SEED).unwrap());
        let v = verify_change(&store, &id).unwrap().expect("has provenance");
        assert!(v.ok(), "valid signature bound to this change: {v:?}");
        assert_eq!(v.actor, actor);
        assert_eq!(v.ts, 42);
    }

    #[test]
    fn an_existing_attestation_is_not_overwritten() {
        // put-if-absent: a second signer (different key) can't replace the first's attestation.
        let d = TmpDir::new();
        let store = Store::open(&d.0).unwrap();
        let id = commit(&store, "x");
        let first = sign::pubkey_of(SEED).unwrap();
        assert!(matches!(sign_change(&store, &id, SEED).unwrap(), SignOutcome::Signed(_)));
        match sign_change(&store, &id, SEED2).unwrap() {
            SignOutcome::AlreadySigned(a) => assert_eq!(a, first, "the first signer's record is kept"),
            other => panic!("expected AlreadySigned, got {other:?}"),
        }
        // and the stored record still verifies as the FIRST actor
        assert_eq!(verify_change(&store, &id).unwrap().unwrap().actor, first);
    }

    #[test]
    fn actor_field_must_match_the_signing_key() {
        // A blob naming actor Y but signed by X's key must NOT verify — `actor` is taken from the signed
        // bytes and the signature is checked against it, so you can't claim to be someone else.
        let d = TmpDir::new();
        let store = Store::open(&d.0).unwrap();
        let id = commit(&store, "x");
        let victim = sign::pubkey_of(SEED2).unwrap(); // the actor we'll falsely claim
        // craft a blob that claims `victim` but sign the bytes with SEED (the attacker's key)
        let msg = signing_bytes(&id.to_hex(), &victim, "x", 42);
        let sig = sign::sign(SEED, msg.as_bytes()).unwrap();
        store.aux_put(NS, &id.0, format!("{msg}\nsig={sig}").as_bytes()).unwrap();
        let v = verify_change(&store, &id).unwrap().unwrap();
        assert!(!v.signature_valid, "the signature is by SEED, not by the claimed victim key");
        assert!(!v.ok());
    }

    #[test]
    fn a_valid_signature_only_proves_the_signer_holds_the_key() {
        // Trust-model clarity: anyone can produce a VALID attestation for a correct change+intent under
        // THEIR OWN key. ok() means "this actor signed it", NOT "this actor is a specific trusted person"
        // — that judgment (repo membership etc.) is the consumer's, layered on top.
        let d = TmpDir::new();
        let store = Store::open(&d.0).unwrap();
        let id = commit(&store, "x");
        assert!(matches!(sign_change(&store, &id, SEED2).unwrap(), SignOutcome::Signed(_)));
        let v = verify_change(&store, &id).unwrap().unwrap();
        assert!(v.ok(), "a self-signed-under-own-key attestation is cryptographically valid");
        assert_eq!(v.actor, sign::pubkey_of(SEED2).unwrap());
    }

    #[test]
    fn provenance_is_bound_to_the_change_and_its_intent() {
        let d = TmpDir::new();
        let store = Store::open(&d.0).unwrap();
        let a = commit(&store, "intent A");
        let b = commit(&store, "intent B");
        let _ = sign_change(&store, &a, SEED).unwrap();
        // a's provenance verifies for a...
        assert!(verify_change(&store, &a).unwrap().unwrap().ok());
        // ...and lifting a's blob onto b (different id + intent) would not verify: store b's aux from a.
        let lifted = store.aux_get(NS, &a.0).unwrap().unwrap();
        store.aux_put(NS, &b.0, &lifted).unwrap();
        let v = verify_change(&store, &b).unwrap().unwrap();
        assert!(!v.signature_valid, "signed change id != b, so the signature is not trusted for b");
        assert!(!v.ok());
    }

    #[test]
    fn a_tampered_intent_breaks_the_binding() {
        let d = TmpDir::new();
        let store = Store::open(&d.0).unwrap();
        let id = commit(&store, "original intent");
        let _ = sign_change(&store, &id, SEED).unwrap();
        // Hand-craft a blob whose signed change id is correct but whose intent digest is for other text,
        // signed by the same key — signature_valid is true, but intent_matches is false.
        let actor = sign::pubkey_of(SEED).unwrap();
        let msg = signing_bytes(&id.to_hex(), &actor, "a lie about the intent", 42);
        let sig = sign::sign(SEED, msg.as_bytes()).unwrap();
        store.aux_put(NS, &id.0, format!("{msg}\nsig={sig}").as_bytes()).unwrap();
        let v = verify_change(&store, &id).unwrap().unwrap();
        assert!(v.signature_valid, "the signature itself is valid");
        assert!(!v.intent_matches, "but it doesn't cover this change's real intent");
        assert!(!v.ok(), "so it's not trusted");
    }
}
