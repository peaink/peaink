# release/keys: the public halves of the release's signing keys

- `mac-codesign.pem`: the Mac app's self-signed code-signing certificate. Its SHA-1 is the bundle's designated requirement (`identifier "<rdns>" and certificate leaf = H"<SHA-1>"`, release/requirement.ts), which macOS and Homebrew check on every upgrade; it never changes.
- `repository.asc`: the apt and rpm repository's OpenPGP key, a certify-only primary with one signing subkey. The repository serves it as `<slug>-archive-keyring.asc` and `.gpg`.
- `repository-signing.pem`: a self-signed certificate of that subkey's RSA key. Nobody trusts it; it exists because gnupg-pkcs11-scd finds a token's keys through certificates, so the signer's PKCS#11 token shows the subkey with it (release/signer/README.md).

All three arrive with the one-time setup (release/infra/README.md, step 1); their private keys exist only in the owner's offline store and in the signer Worker's Secrets Store (release/signer/README.md). Until then the release workflow's dry run signs with throwaway stand-ins (release/throwaway-keys.sh), and a tagged release stops at its signing job.
