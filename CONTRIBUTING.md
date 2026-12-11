# Contributing to VanSpeak

Thank you for helping. A few rules keep the project healthy.

## Sign off every commit (DCO)

By signing off, you certify the [Developer Certificate of Origin 1.1](https://developercertificate.org/): that you wrote the change or have the right to submit it under the project's MIT license. Add the sign-off with `git commit --signoff` (or `-s`), which appends a line like:

```text
Signed-off-by: Your Name <you@example.com>
```

The name and address must match the commit's author. A pull request with an unsigned commit cannot be merged.

## Run the checks locally

Checks run on your machine, not in CI (GitHub Actions only builds and publishes releases). Before opening a pull request:

```sh
git config core.hooksPath tool/hooks    # once: the privacy check runs before every commit and push
tool/gate smoke                         # the tests (README.md lists each one's plain command)
```

A maintainer runs the full set on macOS, Windows (under Wine) and Linux before merging.

## Keep personal data out

The repository is public, and so is everything in a commit, a pull request, an issue and a log. Tests, examples and fixtures use only invented values: the reserved example domains (`example.com`, `example.org`, `example.net`), the documentation IP ranges, phone numbers 555-0100 to 555-0199, home folders written `~/` or under the user `example`, and invented names. Never paste a real address, account, home folder path, host name or someone's words into an issue, a test or a log.

Date your commits in UTC. A commit keeps the time zone of the machine that made it, which says roughly where you live, and a pushed branch keeps it for good. Commit with `TZ=UTC` in your environment (for example `export TZ=UTC` in the shell you commit from); the pre-push hook (`tool/hooks/utc-dates`) refuses a commit or annotated tag whose author, committer or tagger offset is not `+0000`, and prints the one command that repairs it. The same rule runs on GitHub as the `utc-dates` check of every pull request to main, over the whole history and every tag, and the release workflow runs it again before it tags or builds anything.

The privacy check (`tool/privacy-check`, run by the hooks above; README.md § The privacy check lists what it needs) enforces it: text files only; in the shipped examples and the test fixtures every value must be one of the approved placeholders, and every name one from the reviewed list of invented ones; and no secret anywhere (gitleaks, trufflehog, detect-secrets). A finding is fixed in the source, never silenced. A word that is really a public technical term can be added to `tool/privacy/vocabulary.toml` in the same pull request, where a maintainer reviews it.

## How a pull request is merged

A maintainer reviews it, runs the full local checks on the pull request's head, and merges it with a squash. The release pull request is made by release-plz from the conventional commits ([Conventional Commits](https://www.conventionalcommits.org/)), so write commit subjects as `feat(...)`, `fix(...)` and so on.
