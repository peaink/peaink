<!-- SSoT-OK: the versions below are a dated proof record and the pinned tool's version, not the product's version (Cargo.toml holds that). -->

# release/: how the product is versioned, built, signed and published

Everything a release needs lives in this folder, `release-plz.toml` and `.github/workflows/release.yml`, the one GitHub Actions workflow (GitHub Actions is used only for releasing and publishing; tests and linting run locally before a merge). The product's names come from `brand.toml`; nothing here types them.

## Versioning

**One version for Mac, Windows and Linux.** It is written in one place, `Cargo.toml`'s `[workspace.package] version`, and every product crate inherits it (`version.workspace = true`). The release tag is `v<version>`. Nothing else carries the product's version: the Mac bundle's `Info.plist` gets it at bundle time from the same build, and the binaries read it from Cargo at compile time.

**release-plz moves it** (configuration: [`../release-plz.toml`](../release-plz.toml), release-plz 0.4.3 pinned in the workflow). On each push to `main` the workflow runs `release-plz release-pr`: it reads the [conventional commits](https://www.conventionalcommits.org/) since the last `v*` tag, bumps the version (`feat` minor, `fix` and the other types patch, a breaking change major), writes the new section of `CHANGELOG.md` and opens or updates one release pull request. Every product crate is in one `version_group`, so a change to any of them moves all of them to the same number; `git_only = true` reads the last version from the tags, and nothing is published to crates.io.

**A release, start to finish, with no step by a person:**

1. A change merges to `main` (an agent merges after the full local gates on Mac, Windows and Linux).
2. The workflow's `release-pr` job opens or updates the release pull request (`chore(release): vX.Y.Z`).
3. An agent adds the release's narrative and bullets as `release/notes/vX.Y.Z.md` to that pull request (`bun release/check.ts notes X.Y.Z` must pass), runs the gates, and merges it.
4. The push of that merge runs `release-plz release`, which pushes the tag `vX.Y.Z` with the GitHub App's installation token. The workflow refuses to tag without the notes file. A tag pushed with the workflow's own `GITHUB_TOKEN` would not start another workflow, so the App token is what lets the tag start step 5.
5. The tag starts the release run: build on each system, sign, attest, create the GitHub release, publish every channel, verify.

**Checks** (`bun release/check.ts spec` lists them):

- `members` (in the local gate, `moon run inkwire:release-check`): every workspace member is in `release-plz.toml`, either in the `product` group with `git_tag_name = "v{{ version }}"` or with `release = false`; every product crate inherits the workspace version; exactly one package creates the tag; `git_only` on, release-plz's own GitHub release off.
- `tag vX.Y.Z` (the release run's first step): the tag equals the manifest's version, or nothing is built.
- `notes X.Y.Z` (before tagging): the release's notes file has a narrative paragraph and at least four bullets.

**Proved** (2026-12-01, release-plz 0.4.3, a scratch repository holding this workspace): with the tag `v6.8.0` and one `feat(core): …` commit, `release-plz update` moved all five product crates from 6.8.0 to 6.9.0 in one line of `Cargo.toml` and in `Cargo.lock`, and wrote `## [6.9.0](…/compare/v6.8.0...v6.9.0)` with the commit under "Added". Before `git_tag_name` was set on every member, the core's commit counted for the binary only as an included dependency and gave 6.8.1, which is why every member names the tag pattern.

**The first public version** is whatever `[workspace.package] version` says when the first release pull request merges; with no `v*` tag yet, release-plz releases that version as it stands. Set it (for example to 7.0.0) in an ordinary commit before then.

## The pipeline (`.github/workflows/release.yml`)

One workflow, three entrances: a push to `main` (release-plz, above), a `v*` tag (the release), and `workflow_dispatch` with `dry_run` (everything but publishing, with throwaway keys). Jobs, in order:

| Job | Runner | What it does |
| --- | --- | --- |
| plan | ubuntu | the version (`check.ts tag`), the notes (`check.ts notes`), `SOURCE_DATE_EPOCH` from the tag's commit, the local speech engine's plan (`channels.ts local-asr-plan`, below) |
| build-linux | ubuntu | `build-linux.sh`: static musl binary (pinned rustc, `--locked`, every build path remapped, the PII check), the tar.gz, nfpm's .deb and .rpm, `install.sh` |
| build-gnome | ubuntu:26.04 container | `build-gnome.sh`: the GNOME bundle (`linux/gnome/pack.sh`) and the Shell extension zip |
| build-windows | ubuntu | `build-windows.sh`: `dictation.exe` cross-built by `packaging/windows/build.sh` (pinned rustc, cargo-xwin, CRT and SDK; no PDB; `/Brepro`), the zip, the MSIX layout when `channels.ts msix-plan` says build (below), the winget manifests |
| build-msix | windows-2025 | `msix.ps1`: makeappx pack (validates the manifest), unpack and compare, a test install from a throwaway-signed copy, `winget validate`; without an MSIX this release, `winget validate` only |
| build-mac | macos-15 | `packaging/mac/bundle.sh`: the unsigned app bundle |
| sign | ubuntu, environment `release` (a dry run: `dry-run`) | the only job that can reach the keys: rcodesign signs the bundle, gpg signs the .rpm and the apt and rpm indexes, both through the signer's PKCS#11 module (`signer/pkcs11`), which asks the signer Worker for each signature with the job's OIDC token (a release: the deployed Worker; a dry run: the same Worker under wrangler dev in the job, with throwaway keys) |
| verify-mac | macos-15 | `codesign --verify --strict --deep`, the designated requirement against the certificate, `spctl` recorded, the cask through `brew style` and `brew audit --strict` |
| verify-linux-local | ubuntu, dry run | apt and dnf install from the freshly signed repository in four fresh containers |
| release | ubuntu | `SHA256SUMS`, an artifact attestation for every file, the GitHub release (draft, files, published: immutable) |
| publish-tap, publish-msstore, publish-linux-repo | ubuntu, environment `release` | one channel each, idempotent (a second run finds the work done), none waiting on another; publish-msstore also checks the Windows zip is on the release, which is all winget needs from a release (below); it runs only once the repository variable `MSSTORE_PUBLISH` is `true` (infra/README.md step 7) |
| verify-published, verify-brew | ubuntu, macos-15 | from the outside: attestations, checksums, the cask, apt and dnf from R2, `brew fetch` and `brew audit --online` |

**winget** (owner, 2026-12-02): two routes, no classic token. The Microsoft Store is the main one: publish-msstore submits the MSIX, and winget's msstore source lists the certified package. The second is the listing in microsoft/winget-pkgs, which volunteer bots (Dumplings, Anthelion) keep current from our GitHub Releases after one first listing that an agent makes with `winget-first-listing.ts` (infra/README.md step 8). No job of this workflow writes to winget-pkgs; the manifests are still rendered and checked by `winget validate` in every run (build-windows, build-msix), so the first listing's manifests are known good.

Hardening: actions pinned by commit; permissions per job and none at the top; the `release` environment admits only `v*` tags, is the only environment the signer accepts and the only place the publishing credentials resolve; one run at a time per ref; every value interpolated into a script goes through `env`. Checked with actionlint and zizmor (no finding above informational).

## Signing

- **Mac**: the app is signed with the product's own long-lived self-signed certificate (`release/keys/mac-codesign.pem`, decision of 2026-12-01), on Linux, by rcodesign through PKCS#11 (`sign-mac.sh`), with the hardened runtime and entitlements `packaging/mac/signing.toml` names and an explicit designated requirement (`requirement.ts`: rcodesign writes none for a self-signed certificate, and without one macOS would key every permission on the build's hash). Not notarised: Gatekeeper asks once (Open Anyway); Homebrew keeps that approval across upgrades while the requirement holds.
- **Linux**: the .rpm's header and the apt (`InRelease`, `Release.gpg`) and rpm (`repomd.xml.asc`) indexes are signed by the repository key's subkey, by gpg through gnupg-pkcs11-scd (`gpg-pkcs11.sh`, `linux-repo.sh`). The subkey's keygrip depends only on its public key, so the subkey bound once through a local token signs unchanged through the signer's token, which shows it with its certificate `keys/repository-signing.pem`.
- **Windows**: the .exe stays unsigned (owner, 2026-12-01); the Microsoft Store signs the MSIX.
- **Every file**: a GitHub artifact attestation (SLSA build provenance, Sigstore), checked with `gh attestation verify <file> --repo <org>/<repo>`.
- **The keys**: in the company's Cloudflare account, in its Secrets Store, used only by the signer Worker (`signer/README.md`), which signs a DigestInfo only for the `sign` job of `release.yml` on a `v*` tag in the `release` environment of this repository (its GitHub OIDC token, checked with jose: issuer, audience, repository id, environment, ref, workflow, GitHub-hosted runner), logs every request and rate-limits. The masters stay in the owner's offline store. The keys are readable by whoever can deploy code to that Worker, so the Cloudflare account's deploy permission is the trust boundary (decision of 2026-12-02; infra/README.md lists who holds it).

**The MSIX plan** (owner, 2026-12-09): `release/channels.ts msix-plan` decides whether a release builds the MSIX. It is built when `packaging/channels.toml` holds the package identity Partner Center assigned (`msstore_identity_name`, `msstore_publisher`). While that identity is empty and the Store job is off (the repository variable `MSSTORE_PUBLISH` is not `true`), the MSIX is skipped and the zip and every other file still ship; with the identity empty and the Store job on, build-windows refuses. A dry run renders with the real `channels.toml` and decides the same way, so a missing value fails in the dry run, not at the release (v6.12.0 was tagged but never published because the release, unlike its dry run, could not render the MSIX without the identity).

**The local speech engine's helper** (stage 2; off). The optional on-device engine runs in a separate program, the helper (`crates/local-asr`), which no package carries: the app downloads it from its own version's release only when someone chooses the engine (owner, 2026-12-25). One switch, `[local_asr] offer` in `packaging/channels.toml`, decides whether a release makes it; `release/channels.ts local-asr-plan` reads it in the plan job (output `local_asr`: `off` or `build`), and every step below runs only on `build` (`workflow.test.ts` checks each one, and with the plan off the build commands are exactly the ones before the engine):

| Job | With `build` |
| --- | --- |
| build-linux, build-windows | `local-asr/build.sh linux\|windows` builds the helper; `build-linux.sh` / `build-windows.sh --local-asr HELPER` copy it out under its release name (`[assets.local_asr]`) and compile its pin (`<asset> <bytes> <sha256>`, `channels.ts local-asr-pin`) into an app built with the `local-asr` feature (`DICTATION_LOCAL_ASR_HELPER_PIN`); Linux also ships the helper's third-party notices |
| build-mac | `local-asr/build.sh mac` builds the helper, unsigned; `bundle.sh --features local-asr` builds the app with the feature |
| sign | `sign-mac.sh HELPER CERT --identifier <rdns>.local-asr --runtime` signs the helper with the app's key, then its pin goes into `Contents/Resources/local-asr-helper.pin`, which the bundle's signature then seals |
| verify-mac | the helper's signature and designated requirement, the bundle's pin naming it, and the app's own `local-engine status --json` reporting it |
| release | the helpers and the notices are gathered before `SHA256SUMS`, so the sums and the attestations cover them |

The app finds its helper at `https://github.com/<org>/<repo>/releases/download/v<its version>/<asset>` and checks its size and SHA-256 against the pin before it runs it, so a helper is always the one built from the same commit as the app. After an app update the downloaded helper is stale: it keeps working while its protocol matches and the window offers "Update the helper"; a changed or unpinned file is never run (`crates/core/src/local_asr/helper.rs`). Proved locally with the plan off (the dry run's plan step on the real `channels.toml` prints `local_asr=off`) and on (`rehearse-signing.sh` signs a test helper with `--identifier` and pins it into the test bundle).

## Proving it locally (before the repository exists, and after any change here)

The same scripts the workflow runs, on a Mac with OrbStack:

- Linux: `build-linux.sh` in a fresh amd64 `ubuntu:24.04` container (the build-linux job's steps); `build-gnome.sh` in `ubuntu:26.04`.
- Windows: `build-windows.sh` on the Mac (cargo-xwin); the winget manifests with `winget validate` on a Windows host over ssh (`winget-first-listing.ts`'s `wingetValidate`, as `prepare --validate-on <host>` runs it) or against Microsoft's JSON schemas (`check-jsonschema`); `msix.ps1` needs Windows (the dry run's build-msix job); the Store submission with `channels.ts publish --dry-run --channel msstore --channel winget` (prints the `msstore publish` command; nothing is sent).
- Signing, the whole path in one command: `bash release/rehearse-signing.sh <out>`. In a fresh ubuntu:24.04 container it builds the PKCS#11 module and rcodesign from their locks, runs the signer Worker under wrangler dev with throwaway keys and a stand-in for GitHub's token service (`signer/test/mock-oidc.ts`), signs a test local speech engine helper (`sign-mac.sh --identifier`), pins it into a test bundle and signs that (`sign-mac.sh`), and a test .rpm and both repositories (`gpg-pkcs11.sh`, `linux-repo.sh`), and checks that a token for a branch is refused; then, on the Mac, `codesign --verify --strict --deep` and the designated requirement on the bundle (a scratch folder and a rehearsal bundle identifier, never the installed app), and `verify-linux.sh --serve` on the repository. Proved 2026-12-02: all passed, five signatures, apt in debian:stable and ubuntu:24.04 and dnf in fedora:latest and rockylinux:9; again on 2026-12-25 with the helper (signed with the hardened runtime, its designated requirement `identifier "<rdns>.rehearsal.local-asr" and certificate leaf = H"…"`, the bundle's pin naming it).
- Repositories: `verify-linux.sh --serve <repo>` installs from the signed repository in debian, ubuntu, fedora and rocky containers; a tampered index must be refused.
- The signer alone: `bun test release/signer/test/` (every refused token) and `cargo test --locked` in `release/signer/pkcs11/`; both are in `moon run inkwire:release-check`.
- The cask: rendered with `channels.ts render --channel homebrew-tap --assets <dir>`, then `brew style` and `brew audit --cask --strict` in a trusted scratch tap.
