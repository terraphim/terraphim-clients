//! End-to-end zipsign signature checks through `verify_archive_signature`.
//!
//! These tests sign real `.tar.gz` archives in process with `zipsign-api`
//! (the same crate the release tooling uses) and verify them through the
//! public `terraphim_update` API. Nothing is stubbed: the bytes on disk carry
//! a real Ed25519 signature, so a pass means verification really succeeded.
//!
//! They run in the default test set, unlike the `integration-signing` tests in
//! `signature_test.rs`, which need the zipsign CLI and skip without it.
//!
//! The cross-version test uses an archive signed by the zipsign 0.2.2 CLI, so
//! archives signed before the move to zipsign-api 0.3 (#636) still verify.

use base64::Engine;
use flate2::write::GzEncoder;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use tar::Builder;
use tempfile::TempDir;
use terraphim_update::signature::{VerificationResult, verify_archive_signature};
use zipsign_api::sign::copy_and_sign_tar;
use zipsign_api::{SigningKey, VerifyingKey};

/// A fixed test-only seed, so the key pair is the same on every run.
const TEST_SEED: [u8; 32] = [0x5a; 32];
/// A second fixed seed, for the wrong-key case.
const OTHER_SEED: [u8; 32] = [0xa5; 32];

/// Build an unsigned `.tar.gz` holding one small file, in memory.
fn unsigned_archive_bytes() -> Vec<u8> {
    let enc = GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = Builder::new(enc);
    let data = b"terraphim release payload\n";
    let mut header = tar::Header::new_gnu();
    header.set_path("terraphim-agent").unwrap();
    header.set_size(data.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append(&header, &data[..]).unwrap();
    tar.into_inner().unwrap().finish().unwrap()
}

/// Sign `unsigned` with `key`, using `file_name` as the zipsign context (as
/// the release tooling does), and write it to `dir/file_name`.
fn write_signed_archive(dir: &Path, file_name: &str, key: &SigningKey) -> PathBuf {
    let unsigned = unsigned_archive_bytes();
    let mut output = Cursor::new(Vec::new());
    copy_and_sign_tar(
        &mut Cursor::new(unsigned),
        &mut output,
        std::slice::from_ref(key),
        Some(file_name.as_bytes()),
    )
    .expect("zipsign-api signs the archive");
    let path = dir.join(file_name);
    fs::write(&path, output.into_inner()).unwrap();
    path
}

fn public_key_b64(key: &VerifyingKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(key.as_bytes())
}

#[test]
fn signed_archive_verifies_with_its_public_key() {
    let dir = TempDir::new().unwrap();
    let key = SigningKey::from_bytes(&TEST_SEED);
    let archive = write_signed_archive(dir.path(), "terraphim-agent-3.0.0.tar.gz", &key);

    let result =
        verify_archive_signature(&archive, Some(&public_key_b64(&key.verifying_key()))).unwrap();

    assert_eq!(result, VerificationResult::Valid);
}

#[test]
fn tampered_signed_archive_is_rejected() {
    let dir = TempDir::new().unwrap();
    let key = SigningKey::from_bytes(&TEST_SEED);
    let archive = write_signed_archive(dir.path(), "terraphim-agent-3.0.0.tar.gz", &key);

    // Flip one byte of the signed gzip stream: past the 10-byte gzip header,
    // and well before the signature block that zipsign appends at the end.
    let mut bytes = fs::read(&archive).unwrap();
    let unsigned_len = unsigned_archive_bytes().len();
    let offset = 12;
    assert!(
        offset < unsigned_len,
        "the flipped byte is in the signed data"
    );
    bytes[offset] ^= 0xff;
    fs::write(&archive, &bytes).unwrap();

    let result =
        verify_archive_signature(&archive, Some(&public_key_b64(&key.verifying_key()))).unwrap();

    assert!(
        matches!(result, VerificationResult::Invalid { .. }),
        "a tampered archive must be Invalid, got {result:?}"
    );
}

#[test]
fn signed_archive_is_rejected_under_another_key() {
    let dir = TempDir::new().unwrap();
    let key = SigningKey::from_bytes(&TEST_SEED);
    let other = SigningKey::from_bytes(&OTHER_SEED);
    let archive = write_signed_archive(dir.path(), "terraphim-agent-3.0.0.tar.gz", &key);

    let result =
        verify_archive_signature(&archive, Some(&public_key_b64(&other.verifying_key()))).unwrap();

    assert!(
        matches!(result, VerificationResult::Invalid { .. }),
        "a signature under another key must be Invalid, got {result:?}"
    );
}

#[test]
fn renamed_signed_archive_is_rejected() {
    // The file name is the signing context, so a signed asset saved under a
    // different name must not verify.
    let dir = TempDir::new().unwrap();
    let key = SigningKey::from_bytes(&TEST_SEED);
    let archive = write_signed_archive(dir.path(), "terraphim-agent-3.0.0.tar.gz", &key);
    let renamed = dir.path().join("terraphim-agent-9.9.9.tar.gz");
    fs::rename(&archive, &renamed).unwrap();

    let result =
        verify_archive_signature(&renamed, Some(&public_key_b64(&key.verifying_key()))).unwrap();

    assert!(
        matches!(result, VerificationResult::Invalid { .. }),
        "a renamed archive must be Invalid, got {result:?}"
    );
}

#[test]
fn archive_signed_by_zipsign_0_2_2_still_verifies() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/zipsign-0.2.2");
    let signed = fs::read(fixtures.join("signed-v0.2.2.tar.gz")).unwrap();
    let public = fs::read(fixtures.join("test-only.pub")).unwrap();
    assert_eq!(public.len(), 32, "test-only.pub is a raw 32-byte key");

    // The fixture was signed with the context `zipsign-cross-version`, and
    // verify_archive_signature takes the context from the file name.
    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("zipsign-cross-version");
    fs::write(&archive, &signed).unwrap();
    let key_b64 = base64::engine::general_purpose::STANDARD.encode(&public);

    assert_eq!(
        verify_archive_signature(&archive, Some(&key_b64)).unwrap(),
        VerificationResult::Valid
    );

    // The same bytes under another name fail, so the pass above is the
    // signature matching, not a check that accepts anything.
    let other = dir.path().join("zipsign-other-context");
    fs::write(&other, &signed).unwrap();
    assert!(matches!(
        verify_archive_signature(&other, Some(&key_b64)).unwrap(),
        VerificationResult::Invalid { .. }
    ));
}
