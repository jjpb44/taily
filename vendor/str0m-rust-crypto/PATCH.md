# Vendored `str0m-rust-crypto` 0.7.0 (Taily patch)

Upstream `str0m-rust-crypto` enables `dimpl`'s `rcgen` feature, which pulls
`rcgen` configured with `aws-lc-rs` (and dimpl's `rcgen` feature also enables
its own `aws-lc-rs` dependency). Taily wants `ring` as the only C crypto
dependency (static musl friendly, no aws-lc/openssl).

Changes vs crates.io 0.7.0 (see `git diff --no-index` against the registry
crate; only `Cargo.toml` and `src/dtls.rs` differ):
- `dimpl` features: `["rust-crypto", "rcgen"]` -> `["rust-crypto"]`
- added `rcgen = { version = "0.14", default-features = false, features = ["ring"] }`
  and `rand = "0.9"`
- `dtls.rs`: certificate generation moved from
  `dimpl::certificate::generate_self_signed_certificate()` to a local helper
  that generates the same self-signed ECDSA P-256 cert with rcgen + ring.

License: MIT OR Apache-2.0 (same as upstream).
