# zipsign 0.2.2 cross-version fixtures

Copied unchanged from the `zipsign-api` 0.3.0 crate
(`tests/fixtures/cross-version/`, licence MIT OR Apache-2.0).

- `signed-v0.2.2.tar.gz`: signed by the zipsign 0.2.2 CLI (ed25519-dalek 2.x)
  with the context `zipsign-cross-version`.
- `test-only.pub`: the raw 32-byte public half of the throwaway key pair used
  to sign it. It is a test key only and is never trusted for releases.

`tests/zipsign_roundtrip.rs` uses them to show that archives signed before the
move to zipsign-api 0.3 (#636) still verify through `verify_archive_signature`.
