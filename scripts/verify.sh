#!/usr/bin/env bash
# Gate for every change. Run from anywhere inside the repo.
set -uo pipefail

ROOT="$(git rev-parse --show-toplevel)"
CRATE="$ROOT/wyoming_voice_cache"
failed=()

step() {
    local name="$1"; shift
    if "$@" >"/tmp/verify-$$.log" 2>&1; then
        echo "PASS: $name"
    else
        echo "FAIL: $name"
        tail -40 "/tmp/verify-$$.log"
        failed+=("$name")
    fi
}

config_keys_match() {
    python3 - "$CRATE/config.yaml" <<'EOF'
import sys, yaml
cfg = yaml.safe_load(open(sys.argv[1]))
opts, schema = set(cfg.get("options", {})), set(cfg.get("schema", {}))
if opts != schema:
    print("only in options:", sorted(opts - schema))
    print("only in schema:", sorted(schema - opts))
    sys.exit(1)
EOF
}

git_clean_of_untracked() {
    local stray
    stray="$(git -C "$ROOT" status --porcelain --untracked-files=all | grep '^??' || true)"
    [[ -z "$stray" ]] || { echo "$stray"; return 1; }
}

step "debug build" cargo build --manifest-path "$CRATE/Cargo.toml"
step "cargo test" cargo test --manifest-path "$CRATE/Cargo.toml"
step "release build" cargo build --release --manifest-path "$CRATE/Cargo.toml"
step "config.yaml keys" config_keys_match
step "git status" git_clean_of_untracked
rm -f "/tmp/verify-$$.log"

if [[ ${#failed[@]} -eq 0 ]]; then
    echo "VERIFY: ALL PASS"
else
    echo "VERIFY: FAILED (${failed[*]})"
    exit 1
fi
