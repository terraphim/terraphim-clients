#!/usr/bin/env bash
# Sign real nFPM packages with a throwaway key, and install them on Fedora 45.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
SCRIPTS="$ROOT/.github/scripts/nfpm"
NFPM_BIN="${NFPM_BIN:-nfpm}"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/sign-rpms-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
export SOURCE_DATE_EPOCH=1700000000

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

for tool in "$NFPM_BIN" gpg rpmsign rpmkeys docker; do
    command -v "$tool" >/dev/null 2>&1 && continue
    [[ "${REQUIRE_TOOLS:-0}" != "1" ]] || fail "REQUIRE_TOOLS=1: $tool is not available"
    echo "SKIP: $tool is not available" >&2
    exit 0
done

# $1 = name. Creates $TMP/$1.private and $TMP/$1.public.
make_key() {
    local home="$TMP/home-$1"
    mkdir -m 0700 "$home"
    gpg --homedir "$home" --batch --quiet --pinentry-mode loopback --passphrase '' \
        --quick-generate-key "Throwaway $1" rsa4096 sign never
    gpg --homedir "$home" --batch --armor --export-secret-keys > "$TMP/$1.private"
    gpg --homedir "$home" --batch --armor --export > "$TMP/$1.public"
    gpgconf --homedir "$home" --kill all
}

# $1 = private key, $2 = public key, $3 = directory
sign() {
    RPM_SIGNING_KEY="$(cat "$1")" bash "$SCRIPTS/sign-client-rpms.sh" --packages "$3" --public-key "$2"
}

# $1 = message that the failure must contain, $2... = command
must_fail() {
    local message="$1"
    shift
    if "$@" > "$TMP/log" 2>&1; then
        fail "accepted: $* (expected: $message)"
    fi
    grep -Fq -- "$message" "$TMP/log" || fail "wrong error, expected '$message': $(cat "$TMP/log")"
}

make_key release
make_key other

# One package of each architecture, and a DEB that must stay as it is.
mkdir "$TMP/unsigned"
printf '#!/bin/sh\necho fixture\n' > "$TMP/fixture"
chmod 0755 "$TMP/fixture"
while read -r format name target; do
    bash "$SCRIPTS/render-client-nfpm.sh" --format "$format" --binary-name "$name" --version 0.0.1 \
        --target "$target" --binary "$TMP/fixture" --output "$TMP/$format-$name.yaml" >/dev/null
    "$NFPM_BIN" pkg --packager "$format" --config "$TMP/$format-$name.yaml" --target "$TMP/unsigned"
done <<'EOF'
rpm terraphim-agent x86_64-unknown-linux-musl
rpm terraphim-grep aarch64-unknown-linux-musl
deb terraphim-agent x86_64-unknown-linux-musl
EOF
(cd "$TMP/unsigned" && sha256sum -- *.deb *.rpm > test.package-sha256sums.txt)

# Fedora refuses the unsigned packages. Without this, the check is worthless.
must_fail "signature" bash "$SCRIPTS/check-signed-rpms.sh" "$TMP/unsigned" "$TMP/release.public"

cp -R "$TMP/unsigned" "$TMP/signed"
sign "$TMP/release.private" "$TMP/release.public" "$TMP/signed"
bash "$SCRIPTS/check-signed-rpms.sh" "$TMP/signed" "$TMP/release.public"
must_fail "signature" bash "$SCRIPTS/check-signed-rpms.sh" "$TMP/signed" "$TMP/other.public"
cmp "$TMP/unsigned/"*.deb "$TMP/signed/"*.deb
! diff -q "$TMP/unsigned/test.package-sha256sums.txt" "$TMP/signed/test.package-sha256sums.txt" >/dev/null ||
    fail "the checksum file still names the unsigned packages"

# Refusals leave the packages as they were.
cp -R "$TMP/unsigned" "$TMP/refused"
must_fail "does not belong to" sign "$TMP/other.private" "$TMP/release.public" "$TMP/refused"
must_fail "RPM_SIGNING_KEY is empty" sign /dev/null "$TMP/release.public" "$TMP/refused"
diff -r "$TMP/unsigned" "$TMP/refused"

# A package that the checksum file does not name stops the signing of all.
cp -R "$TMP/unsigned" "$TMP/unlisted"
sed -i '/terraphim-grep/d' "$TMP/unlisted/test.package-sha256sums.txt"
cp -R "$TMP/unlisted" "$TMP/unlisted-before"
must_fail "is not in test.package-sha256sums.txt" \
    sign "$TMP/release.private" "$TMP/release.public" "$TMP/unlisted"
diff -r "$TMP/unlisted-before" "$TMP/unlisted"

# A package that is not the tested one is not signed.
printf 'x' >> "$TMP/refused/terraphim-agent-0.0.1-1.x86_64.rpm"
must_fail "FAILED" sign "$TMP/release.private" "$TMP/release.public" "$TMP/refused"

echo "client RPM signing tests passed"
