# keys.Dockerfile: the tools release/keys.sh openpgp needs (SoftHSM, OpenSC, GnuPG with gnupg-pkcs11-scd), for running
# the one-time key ceremony on a Mac in a container with no network (release/infra/README.md, step 1):
#   docker build -t release-keys -f release/infra/keys.Dockerfile release/infra
#   docker run --rm --network none -v "$PWD:/w:ro" -v <ram disk>:/k release-keys bash /w/release/keys.sh openpgp /k/repo.key /k/openpgp
FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates openssl softhsm2 opensc gnupg gpg-agent gnupg-pkcs11-scd \
    && rm -rf /var/lib/apt/lists/*
