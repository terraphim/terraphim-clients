#!/usr/bin/env bash
# Sign the finished client RPMs of one target in place, and update the RPM
# lines of their package-sha256sums file.
#
# The packages are built and tested in a job without secrets. This script runs
# afterwards, in a job that builds nothing. It accepts a package only when the
# signature is the single difference from the tested bytes.

set -euo pipefail

usage() {
    cat >&2 <<'EOF'
Usage: sign-client-rpms.sh --packages DIR --public-key FILE

DIR holds the packages of one target and one *.package-sha256sums.txt.
FILE is the public key in this repository. RPM_SIGNING_KEY (environment) must
hold the matching armoured private key, without a passphrase.
EOF
    exit 2
}

fail() {
    echo "sign-client-rpms: $*" >&2
    exit 1
}

# Write everything after the signature header of $1 to $2. The layout is a
# 96-byte lead, then the signature header: 16 bytes, 16 more per index entry,
# and the data, padded to 8 bytes. The main header (8e ad e8) and the payload
# follow.
without_signature() {
    local rpm_file="$1" output="$2" entries size end
    entries=$((16#$(od -An -tx1 -j104 -N4 "$rpm_file" | tr -d ' \n')))
    size=$((16#$(od -An -tx1 -j108 -N4 "$rpm_file" | tr -d ' \n')))
    end=$(( (96 + 16 + 16 * entries + size + 7) / 8 * 8 ))
    [[ "$(od -An -tx1 -j"$end" -N3 "$rpm_file" | tr -d ' \n')" == "8eade8" ]] ||
        fail "no RPM main header at offset $end in $rpm_file"
    tail -c "+$((end + 1))" "$rpm_file" > "$output"
}

PACKAGES=""
PUBLIC_KEY=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --packages) PACKAGES="${2:-}"; shift 2 ;;
        --public-key) PUBLIC_KEY="${2:-}"; shift 2 ;;
        *) usage ;;
    esac
done
[[ -d "$PACKAGES" && -n "$PUBLIC_KEY" ]] || usage
[[ -s "$PUBLIC_KEY" ]] || fail "missing public key: $PUBLIC_KEY"
# A secret that does not exist reaches a workflow step as an empty string.
[[ -n "${RPM_SIGNING_KEY:-}" ]] || fail "RPM_SIGNING_KEY is empty"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/sign-rpms.XXXXXX")"
export GNUPGHOME="$WORK/gnupg"
mkdir -m 0700 "$GNUPGHOME" "$WORK/rpmdb"
cleanup() {
    gpgconf --kill all || true
    rm -rf "$WORK"
}
trap cleanup EXIT

gpg --batch --quiet --import <<<"$RPM_SIGNING_KEY"
unset RPM_SIGNING_KEY
fingerprint() { awk -F: '$1 == "fpr" { print $10; exit }'; }
KEY="$(gpg --batch --with-colons --list-secret-keys | fingerprint)"
EXPECTED_KEY="$(gpg --batch --with-colons --show-keys "$PUBLIC_KEY" | fingerprint)"
[[ -n "$KEY" && "$KEY" == "$EXPECTED_KEY" ]] ||
    fail "RPM_SIGNING_KEY ($KEY) does not belong to $PUBLIC_KEY ($EXPECTED_KEY)"
# A keyring that trusts only the public key, for the check of the result.
rpmkeys --dbpath "$WORK/rpmdb" --import "$PUBLIC_KEY"

shopt -s nullglob
sums=("$PACKAGES"/*.package-sha256sums.txt)
rpms=("$PACKAGES"/*.rpm)
[[ "${#sums[@]}" -eq 1 ]] || fail "expected one package-sha256sums file in $PACKAGES"
[[ "${#rpms[@]}" -gt 0 ]] || fail "no RPM in $PACKAGES"
(cd "$PACKAGES" && sha256sum --strict -c "$(basename "${sums[0]}")")
# sha256sum checks only the files that the list names. An RPM without a line
# was not tested, so it gets no signature.
for rpm_file in "${rpms[@]}"; do
    name="$(basename "$rpm_file")"
    grep -Fxq -- "$(sha256sum "$rpm_file" | cut -d' ' -f1)  $name" "${sums[0]}" ||
        fail "$name is not in $(basename "${sums[0]}")"
done

for rpm_file in "${rpms[@]}"; do
    name="$(basename "$rpm_file")"
    signed="$WORK/$name"
    cp "$rpm_file" "$signed"
    # Ubuntu configures a gpg path that does not exist there.
    rpmsign --define "__gpg $(command -v gpg)" --define "_gpg_name $KEY" --define "_gpg_path $GNUPGHOME" \
        --define "_gpg_digest_algo sha256" --addsign "$signed"

    without_signature "$rpm_file" "$WORK/before"
    without_signature "$signed" "$WORK/after"
    cmp "$WORK/before" "$WORK/after" || fail "signing changed more than the signature of $name"
    result="$(rpmkeys --dbpath "$WORK/rpmdb" --checksig "$signed")" || fail "bad signature: $result"
    # An unsigned package also passes --checksig, but only with "digests OK".
    [[ "$result" == *" signatures OK" ]] || fail "no signature: $result"

    old_sum="$(sha256sum "$rpm_file" | cut -d' ' -f1)"
    new_sum="$(sha256sum "$signed" | cut -d' ' -f1)"
    sed -i "s/^$old_sum  $name\$/$new_sum  $name/" "${sums[0]}"
    cp "$signed" "$rpm_file"
    echo "signed $name with $KEY"
done

# This fails when a line above was not replaced.
(cd "$PACKAGES" && sha256sum --strict -c "$(basename "${sums[0]}")")
