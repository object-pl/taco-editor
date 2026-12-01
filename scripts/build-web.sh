#!/usr/bin/env bash
# Builds the web bundle: the wasm module of apps/taco-web, its JavaScript loader, the page and the
# fonts, into web/dist (or $OUT). Serve it with `taco-node run --web-assets web/dist ...`.
#
#   scripts/build-web.sh
#
# Needs: the wasm32-unknown-unknown target, `wasm-bindgen` 0.2.130 (the crate pins the version;
# `cargo install wasm-bindgen-cli --version 0.2.130 --locked`), and a clang that can target wasm32
# (ring, which iroh uses for QUIC, has C and assembly to build). clang comes from $CC_wasm32_unknown_unknown,
# from PATH, or from an LLVM unpacked in ~/tools or ~/browser-taco/tools.
set -euo pipefail
cd "$(dirname "$0")/.."

out="${OUT:-web/dist}"

if [ -z "${CC_wasm32_unknown_unknown:-}" ]; then
    if command -v clang >/dev/null 2>&1; then
        CC_wasm32_unknown_unknown="$(command -v clang)"
    else
        for c in "$HOME"/tools/clang+llvm-*/bin/clang "$HOME"/tools/clang+llvm-*/bin/clang.exe \
                 "$HOME"/browser-taco/tools/LLVM-*/bin/clang; do
            [ -f "$c" ] && CC_wasm32_unknown_unknown="$c"
        done
    fi
fi
if [ -z "${CC_wasm32_unknown_unknown:-}" ]; then
    echo "clang with the wasm32 target not found: install LLVM or set CC_wasm32_unknown_unknown" >&2
    exit 1
fi
export CC_wasm32_unknown_unknown
llvm_bin="$(dirname "$CC_wasm32_unknown_unknown")"
for ar in "$llvm_bin/llvm-ar" "$llvm_bin/llvm-ar.exe"; do
    [ -f "$ar" ] && export AR_wasm32_unknown_unknown="$ar"
done

# getrandom 0.3 and later choose the JavaScript backend only when told so. RUSTFLAGS replaces the
# setting in .cargo/config.toml, so the flag is repeated here and any flags of the caller are kept.
export RUSTFLAGS="${RUSTFLAGS:-} --cfg getrandom_backend=\"wasm_js\""

# The tree-sitter grammars (syntax colours and folds) are C and need the libc subset that
# tree-sitter-language ships. `WEB_GRAMMARS=0` builds the page without them (about 5 MB smaller).
features=()
if [ "${WEB_GRAMMARS:-1}" != "0" ]; then
    cargo fetch --locked --target wasm32-unknown-unknown -q
    ts_dir=$(find "${CARGO_HOME:-$HOME/.cargo}/registry/src" -maxdepth 2 -type d -name 'tree-sitter-language-*' 2>/dev/null | sort | tail -1)
    if [ -n "$ts_dir" ]; then
        # The shim's stdint.h would replace clang's and break ring (UINT32_C), but its other headers (stdlib.h,
        # string.h, ...) take size_t from it. So the folder gets the other headers and a stdint.h that is
        # clang's own plus size_t.
        libc="${CARGO_TARGET_DIR:-target}/wasm-libc-subset"
        rm -rf "$libc"
        mkdir -p "$libc"
        for h in "$ts_dir"/wasm/include/*.h; do
            case "$(basename "$h")" in stdint.h) ;; *) cp "$h" "$libc/" ;; esac
        done
        printf '#include_next <stdint.h>
#include <stddef.h>
' > "$libc/stdint.h"
        export CFLAGS_wasm32_unknown_unknown="-I$libc"
        features=(--features grammars)
    else
        echo "tree-sitter-language not found: building without the grammars" >&2
    fi
fi

cargo build --profile web --target wasm32-unknown-unknown -p taco-web "${features[@]}" ${CARGO_JOBS:+-j "$CARGO_JOBS"}

target_dir="${CARGO_TARGET_DIR:-target}"
rm -rf "$out"
mkdir -p "$out/fonts"
wasm-bindgen --target web --no-typescript --out-dir "$out" "$target_dir/wasm32-unknown-unknown/web/taco_web.wasm"
if command -v wasm-opt >/dev/null 2>&1; then
    wasm-opt -Os -o "$out/taco_web_bg.wasm" "$out/taco_web_bg.wasm"
fi
cp web/index.html "$out/"
cp assets/fonts/IBMPlex*.ttf assets/fonts/LICENSE-IBMPlex.txt "$out/fonts/"
ls -l "$out" "$out/fonts"
