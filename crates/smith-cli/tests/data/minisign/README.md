Test fixtures for `smith update`'s signature check (`crates/smith-cli/src/update.rs`), made with the `minisign`
crate's signer, like `minisign -S -t "smith v9.9.9 sha256.sum"`:

- `test-key.pub`: the test public key (its secret key was thrown away);
- `sha256.sum.minisig`: `sha256.sum` signed by it, for release 9.9.9;
- `other-version.minisig`: the same, but naming release 9.9.8;
- `other-key.minisig`: `sha256.sum` signed by another key.
