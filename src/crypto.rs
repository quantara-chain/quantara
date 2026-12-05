//! Post-quantum keys, addresses, and stealth outputs.
//!
//! Primitives (all from maintained libraries, none hand-rolled):
//! - ML-DSA-65 (FIPS 204) via the RustCrypto `ml-dsa` crate, for spend authorization.
//! - ML-KEM-768 (FIPS 203) via the RustCrypto `ml-kem` crate, for output delivery.
//! - ChaCha20-Poly1305 (RFC 8439) for the encrypted payload.
//! - SHA3 for key derivation and the spend commitment.
//!
//! # Why the spend key is long-term
//!
//! Elliptic-curve stealth addresses compute a one-time key as
//! `P = spend_pk + H(shared)·G`. The sender can compute `P` from public data.
//! Only the recipient can compute the matching private key, because they alone
//! know `spend_sk`. ML-DSA has no such public key homomorphism. Deriving a fresh
//! ML-DSA key from the ML-KEM shared secret looks like a one-time address, but
//! the sender *also* learns that shared secret when they encapsulate, so they
//! could recompute the spend key and take the money back.
//!
//! Quantara therefore publishes a long-term ML-DSA spend key inside the address and
//! hides it on chain behind `spend_commit = SHA3-256(spend_pk || rho)`. The
//! sender chooses the 32-byte blinding `rho`, encrypts it to the recipient's
//! ML-KEM view key, and can build the commitment. They cannot sign, because they
//! do not have the spend seed. Scanning tries every output; a hit requires both
//! a successful AEAD open and a commitment match. Unspent outputs do not contain
//! either public key.
//!
//! Spending reveals the long-term spend key, so a wallet's *spends* are linkable
//! to each other. Other unspent outputs stay unlinkable, because linking them
//! would require their secret `rho`. Amounts stay public. See the README.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Keypair as _, MlDsa65, Signature, Signer as _,
    SigningKey, Verifier as _, VerifyingKey,
};
use ml_kem::kem::{Decapsulate, Encapsulate};
use ml_kem::{DecapsulationKey, EncapsulationKey, KeyExport as _, MlKem768};

use crate::error::{Result, err};
use crate::hashutil::{sha3_256_tagged, sha3_512_tagged};
use crate::params::{
    ADDRESS_PREFIX, ADDRESS_VERSION, COMMIT_LEN, KEM_CT_LEN, KEM_EK_LEN, MASTER_SEED_LEN,
    MAX_MEMO_BYTES, RHO_LEN,
    SIG_LEN, SPEND_PK_LEN, SPEND_SEED_LEN, VIEW_SEED_LEN,
};

pub struct WalletKeys {
    master: [u8; MASTER_SEED_LEN],
    view_seed: [u8; VIEW_SEED_LEN],
    spend_seed: [u8; SPEND_SEED_LEN],
    view_ek: Vec<u8>,
    spend_pk: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressKeys {
    pub view_ek: Vec<u8>,
    pub spend_pk: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedOutput {
    pub kem_ct: Vec<u8>,
    pub view_tag: u8,
    pub payload: Vec<u8>,
    pub spend_commit: [u8; COMMIT_LEN],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedOutput {
    pub rho: [u8; RHO_LEN],
    pub memo: String,
}

impl WalletKeys {
    pub fn generate() -> Self {
        let mut master = [0u8; MASTER_SEED_LEN];
        getrandom::fill(&mut master).expect("OS random number generator");
        Self::from_master(master)
    }

    pub fn from_master(master: [u8; MASTER_SEED_LEN]) -> Self {
        let view_seed = sha3_512_tagged("QNTA/view-root/v1", &[&master]);
        let spend_seed = sha3_256_tagged("QNTA/spend-root/v1", &[&master]);
        let dk = decapsulation_from_seed(&view_seed);
        let ek = dk.encapsulation_key().to_bytes();
        let sk = signing_from_seed(&spend_seed);
        let pk = sk.verifying_key().encode();
        Self {
            master,
            view_seed,
            spend_seed,
            view_ek: ek.as_slice().to_vec(),
            spend_pk: pk.as_slice().to_vec(),
        }
    }

    pub fn master_seed(&self) -> &[u8; MASTER_SEED_LEN] {
        &self.master
    }

    pub fn spend_pk(&self) -> &[u8] {
        &self.spend_pk
    }

    pub fn address_keys(&self) -> AddressKeys {
        AddressKeys {
            view_ek: self.view_ek.clone(),
            spend_pk: self.spend_pk.clone(),
        }
    }

    /// Short bech32m id derived from a hash of the public keys. Share this.
    /// Paying it requires the matching payment code, which a node can store.
    pub fn address(&self) -> String {
        encode_address_id(&self.view_ek, &self.spend_pk)
    }

    /// Full payment code. It contains the ML-KEM and ML-DSA public keys.
    pub fn paycode(&self) -> String {
        encode_paycode(&self.view_ek, &self.spend_pk)
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let sk = signing_from_seed(&self.spend_seed);
        let sig = sk
            .try_sign(message)
            .map_err(|_| err("ML-DSA signing failed"))?;
        let bytes = sig.encode();
        debug_assert_eq!(bytes.len(), SIG_LEN);
        Ok(bytes.as_slice().to_vec())
    }
}

pub fn address_id(view_ek: &[u8], spend_pk: &[u8]) -> [u8; 32] {
    crate::hashutil::sha3_256_tagged("QNTA/address-id/v1", &[view_ek, spend_pk])
}

pub fn encode_address_id(view_ek: &[u8], spend_pk: &[u8]) -> String {
    let id = address_id(view_ek, spend_pk);
    let mut payload = Vec::with_capacity(33);
    payload.push(0x02);
    payload.extend_from_slice(&id);
    crate::bech32m::encode("qnta", &payload).expect("short address encodes")
}

pub fn encode_paycode(view_ek: &[u8], spend_pk: &[u8]) -> String {
    assert_eq!(view_ek.len(), KEM_EK_LEN);
    assert_eq!(spend_pk.len(), SPEND_PK_LEN);
    let mut payload = Vec::with_capacity(1 + KEM_EK_LEN + SPEND_PK_LEN);
    payload.push(ADDRESS_VERSION);
    payload.extend_from_slice(view_ek);
    payload.extend_from_slice(spend_pk);
    crate::bech32m::encode("qnta", &payload).expect("payment code encodes")
}

/// Decode a full payment code into keys. A short address id is rejected here
/// because the hash does not contain the keys a sender must use.
pub fn decode_address(address: &str) -> Result<AddressKeys> {
    let bytes = crate::bech32m::decode("qnta", address)?;
    if bytes.first() == Some(&0x02) {
        return Err(err(
            "this is a short qnta1 address id, not a payment code; look the code up or paste the full payment code",
        ));
    }
    if bytes.first() != Some(&ADDRESS_VERSION) || bytes.len() != 1 + KEM_EK_LEN + SPEND_PK_LEN {
        return Err(err("unsupported Quantara address version"));
    }
    let view_ek = bytes[1..1 + KEM_EK_LEN].to_vec();
    let spend_pk = bytes[1 + KEM_EK_LEN..].to_vec();
    let _ = encapsulation_from_bytes(&view_ek)?;
    let _ = verifying_from_bytes(&spend_pk)?;
    Ok(AddressKeys { view_ek, spend_pk })
}

pub fn decode_address_id(address: &str) -> Result<[u8; 32]> {
    let bytes = crate::bech32m::decode("qnta", address)?;
    if bytes.first() != Some(&0x02) || bytes.len() != 33 {
        return Err(err("not a short Quantara address id"));
    }
    let mut id = [0u8; 32];
    id.copy_from_slice(&bytes[1..]);
    Ok(id)
}

/// Build one stealth output paying `value` base units to `recipient`.
pub fn seal_output(
    inputs_hash: &[u8; 32],
    index: u32,
    value: u64,
    recipient: &AddressKeys,
    memo: &str,
) -> Result<SealedOutput> {
    if memo.len() > MAX_MEMO_BYTES {
        return Err(err(format!("memo is longer than {MAX_MEMO_BYTES} bytes")));
    }
    if !memo.is_ascii() && std::str::from_utf8(memo.as_bytes()).is_err() {
        return Err(err("memo is not valid UTF-8"));
    }
    let ek = encapsulation_from_bytes(&recipient.view_ek)?;
    let (ct, shared) = ek.encapsulate();
    let ss = shared.as_slice();
    let ct_bytes = ct.as_slice();
    debug_assert_eq!(ct_bytes.len(), KEM_CT_LEN);

    let mut rho = [0u8; RHO_LEN];
    getrandom::fill(&mut rho).map_err(|e| err(format!("random: {e}")))?;

    let context = output_context(inputs_hash, ct_bytes, index);
    let view_tag = view_tag_of(ss);
    let spend_commit = spend_commit(&recipient.spend_pk, &rho);
    let payload = encrypt_payload(&context, value, ss, &rho, memo)?;
    Ok(SealedOutput {
        kem_ct: ct_bytes.to_vec(),
        view_tag,
        payload,
        spend_commit,
    })
}

/// Try to open an output with this wallet. `Ok(None)` means it is not ours
/// (or it was tampered). Only a commitment match credits the output.
pub fn open_output(
    keys: &WalletKeys,
    inputs_hash: &[u8; 32],
    index: u32,
    value: u64,
    sealed: &SealedOutput,
) -> Result<Option<OpenedOutput>> {
    if sealed.kem_ct.len() != KEM_CT_LEN {
        return Ok(None);
    }
    let dk = decapsulation_from_seed(&keys.view_seed);
    let shared = match dk.decapsulate_slice(&sealed.kem_ct) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    let ss = shared.as_slice();
    if view_tag_of(ss) != sealed.view_tag {
        return Ok(None);
    }
    let context = output_context(inputs_hash, &sealed.kem_ct, index);
    let Some((rho, memo)) = decrypt_payload(&context, value, ss, &sealed.payload)? else {
        return Ok(None);
    };
    let commit = spend_commit(&keys.spend_pk, &rho);
    if commit != sealed.spend_commit {
        return Ok(None);
    }
    Ok(Some(OpenedOutput { rho, memo }))
}

pub fn verify_spend(spend_pk: &[u8], message: &[u8], signature: &[u8]) -> Result<()> {
    if spend_pk.len() != SPEND_PK_LEN {
        return Err(err("spend public key has the wrong length"));
    }
    if signature.len() != SIG_LEN {
        return Err(err("ML-DSA signature has the wrong length"));
    }
    let vk = verifying_from_bytes(spend_pk)?;
    let sig = signature_from_bytes(signature)?;
    vk.verify(message, &sig)
        .map_err(|_| err("ML-DSA signature did not verify"))
}

pub fn spend_commit(spend_pk: &[u8], rho: &[u8; RHO_LEN]) -> [u8; COMMIT_LEN] {
    sha3_256_tagged("QNTA/spend-commit/v1", &[spend_pk, rho])
}

pub fn output_context(inputs_hash: &[u8; 32], kem_ct: &[u8], index: u32) -> [u8; 32] {
    sha3_256_tagged(
        "QNTA/out-context/v1",
        &[inputs_hash, kem_ct, &index.to_le_bytes()],
    )
}

pub fn signing_message(sighash: &[u8; 32]) -> Vec<u8> {
    let mut msg = b"QNTA/ml-dsa-sighash/v1".to_vec();
    msg.extend_from_slice(sighash);
    msg
}

fn view_tag_of(shared: &[u8]) -> u8 {
    sha3_256_tagged("QNTA/view-tag/v1", &[shared])[0]
}

fn encrypt_payload(
    context: &[u8; 32],
    value: u64,
    shared: &[u8],
    rho: &[u8; RHO_LEN],
    memo: &str,
) -> Result<Vec<u8>> {
    let key = aead_key(shared, context);
    let mut plain = Vec::with_capacity(RHO_LEN + 8 + 2 + memo.len());
    plain.extend_from_slice(rho);
    plain.extend_from_slice(&value.to_le_bytes());
    let memo_bytes = memo.as_bytes();
    plain.extend_from_slice(&(memo_bytes.len() as u16).to_le_bytes());
    plain.extend_from_slice(memo_bytes);
    let cipher = ChaCha20Poly1305::new_from_slice(&key).map_err(|_| err("bad AEAD key"))?;
    // The key is unique per output (it commits to a fresh ML-KEM ciphertext),
    // so a zero nonce cannot collide with another message under the same key.
    let nonce = Nonce::from_slice(&[0u8; 12]);
    let aad = aad_bytes(context, value);
    cipher
        .encrypt(
            nonce,
            Payload {
                msg: &plain,
                aad: &aad,
            },
        )
        .map_err(|_| err("AEAD encryption failed"))
}

fn decrypt_payload(
    context: &[u8; 32],
    value: u64,
    shared: &[u8],
    payload: &[u8],
) -> Result<Option<([u8; RHO_LEN], String)>> {
    let key = aead_key(shared, context);
    let cipher = ChaCha20Poly1305::new_from_slice(&key).map_err(|_| err("bad AEAD key"))?;
    let nonce = Nonce::from_slice(&[0u8; 12]);
    let aad = aad_bytes(context, value);
    let plain = match cipher.decrypt(
        nonce,
        Payload {
            msg: payload,
            aad: &aad,
        },
    ) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    if plain.len() < RHO_LEN + 8 + 2 {
        return Ok(None);
    }
    let mut rho = [0u8; RHO_LEN];
    rho.copy_from_slice(&plain[..RHO_LEN]);
    let mut value_bytes = [0u8; 8];
    value_bytes.copy_from_slice(&plain[RHO_LEN..RHO_LEN + 8]);
    let embedded = u64::from_le_bytes(value_bytes);
    if embedded != value {
        return Ok(None);
    }
    let memo_len = u16::from_le_bytes([plain[RHO_LEN + 8], plain[RHO_LEN + 9]]) as usize;
    let memo_bytes = &plain[RHO_LEN + 10..];
    if memo_bytes.len() != memo_len || memo_len > MAX_MEMO_BYTES {
        return Ok(None);
    }
    let memo = match std::str::from_utf8(memo_bytes) {
        Ok(s) => s.to_string(),
        Err(_) => return Ok(None),
    };
    Ok(Some((rho, memo)))
}

fn aead_key(shared: &[u8], context: &[u8; 32]) -> [u8; 32] {
    sha3_256_tagged("QNTA/aead-key/v1", &[shared, context])
}

fn aad_bytes(context: &[u8; 32], value: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + 8);
    aad.extend_from_slice(context);
    aad.extend_from_slice(&value.to_le_bytes());
    aad
}

fn signing_from_seed(seed: &[u8; SPEND_SEED_LEN]) -> SigningKey<MlDsa65> {
    let arr = ml_dsa::Seed::try_from(seed.as_slice()).expect("32-byte ML-DSA seed");
    SigningKey::<MlDsa65>::from_seed(&arr)
}

fn verifying_from_bytes(bytes: &[u8]) -> Result<VerifyingKey<MlDsa65>> {
    let enc = EncodedVerifyingKey::<MlDsa65>::try_from(bytes)
        .map_err(|_| err("ML-DSA public key has the wrong length"))?;
    Ok(VerifyingKey::<MlDsa65>::decode(&enc))
}

fn signature_from_bytes(bytes: &[u8]) -> Result<Signature<MlDsa65>> {
    let enc = EncodedSignature::<MlDsa65>::try_from(bytes)
        .map_err(|_| err("ML-DSA signature has the wrong length"))?;
    Signature::<MlDsa65>::decode(&enc).ok_or_else(|| err("ML-DSA signature did not decode"))
}

fn decapsulation_from_seed(seed: &[u8; VIEW_SEED_LEN]) -> DecapsulationKey<MlKem768> {
    let arr = ml_kem::Seed::try_from(seed.as_slice()).expect("64-byte ML-KEM seed");
    DecapsulationKey::<MlKem768>::from_seed(arr)
}

fn encapsulation_from_bytes(bytes: &[u8]) -> Result<EncapsulationKey<MlKem768>> {
    let arr = <ml_kem::kem::Key<EncapsulationKey<MlKem768>>>::try_from(bytes)
        .map_err(|_| err("ML-KEM encapsulation key has the wrong length"))?;
    EncapsulationKey::<MlKem768>::new(&arr).map_err(|_| err("ML-KEM encapsulation key was rejected"))
}

/// Library key sizes must match the constants consensus uses on the wire.
pub fn assert_library_sizes() -> Result<()> {
    let keys = WalletKeys::from_master([7u8; 32]);
    if keys.spend_pk.len() != SPEND_PK_LEN {
        return Err(err(format!(
            "ML-DSA-65 public key is {} bytes, consensus expects {SPEND_PK_LEN}",
            keys.spend_pk.len()
        )));
    }
    if keys.view_ek.len() != KEM_EK_LEN {
        return Err(err(format!(
            "ML-KEM-768 encapsulation key is {} bytes, consensus expects {KEM_EK_LEN}",
            keys.view_ek.len()
        )));
    }
    let sig = keys.sign(b"size-check")?;
    if sig.len() != SIG_LEN {
        return Err(err(format!(
            "ML-DSA-65 signature is {} bytes, consensus expects {SIG_LEN}",
            sig.len()
        )));
    }
    let addr = decode_address(&keys.paycode())?;
    assert_eq!(keys.address(), encode_address_id(&keys.view_ek, &keys.spend_pk));
    assert!(keys.address().starts_with(ADDRESS_PREFIX));
    assert!(keys.address().len() < 120);
    let _ = addr;
    let inputs = [9u8; 32];
    let sealed = seal_output(&inputs, 0, 1, &addr, "n")?;
    if sealed.kem_ct.len() != KEM_CT_LEN {
        return Err(err(format!(
            "ML-KEM-768 ciphertext is {} bytes, consensus expects {KEM_CT_LEN}",
            sealed.kem_ct.len()
        )));
    }
    Ok(())
}
