#!/usr/bin/env bash
# nextest and the server fixture both use aws-lc-sys. GCC 9.4 on the Pop!_OS
# runner fails its memcmp correctness check. Keep any configured compiler.
set -euo pipefail
if [[ $OSTYPE == linux* && -z ${CC:-} ]] && command -v clang >/dev/null; then
    export CC=clang
fi
exec cargo install "$@"
