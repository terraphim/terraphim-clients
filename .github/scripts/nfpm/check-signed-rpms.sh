#!/usr/bin/env bash
# Install every RPM in a directory on Fedora 45, which refuses a package
# without a signature from a trusted key. It trusts only the given public key.
#
# Usage: check-signed-rpms.sh DIR PUBLIC_KEY

set -euo pipefail

# Pinned: a moving tag once changed the signature policy during a release.
IMAGE="fedora:45@sha256:a7d72ba2745b100a3351087472e5ee7b2450af7cf331e7673007e3817612839c"

[[ $# -eq 2 && -d "$1" && -s "$2" ]] || {
    echo "Usage: check-signed-rpms.sh DIR PUBLIC_KEY" >&2
    exit 2
}

# --ignorearch: the packages have no scriptlets, so nothing in them runs, and
# one machine can check both architectures.
docker run --rm --network none \
    -v "$(realpath "$1"):/packages:ro" \
    -v "$(realpath "$2"):/public-key.asc:ro" \
    "$IMAGE" sh -euc '
        rpm --import /public-key.asc
        rpm -Uvh --ignorearch /packages/*.rpm
    '
