#!/usr/bin/env bash
# Gate for every change. Run from anywhere inside the repo.
set -uo pipefail

ROOT="$(git rev-parse --show-toplevel)"
CRATE="$ROOT/wyoming_voice_cache"
IMAGE="wyoming-voice-cache:verify"
LOG="$(mktemp)"
SMOKE_DIR="$(mktemp -d)"
SMOKE_NAME="wvc-verify-$$"
failed=()

# Run docker directly, or through `sg docker` when the docker group was added after this login.
docker_cmd() {
    if docker info >/dev/null 2>&1; then
        docker "$@"
    elif id -nG "$USER" | tr ' ' '\n' | grep -qx docker; then
        sg docker -c "$(printf '%q ' docker "$@")"
    else
        echo "docker is not usable by $USER"
        return 1
    fi
}

cleanup() {
    docker_cmd rm -f "$SMOKE_NAME" >/dev/null 2>&1
    rm -rf "$LOG" "$SMOKE_DIR"
}
trap cleanup EXIT

step() {
    local name="$1"; shift
    if "$@" >"$LOG" 2>&1; then
        echo "PASS: $name"
    else
        echo "FAIL: $name"
        tail -40 "$LOG" | sed 's/^/    /'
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

docker_build() {
    local base
    base="$(python3 -c "import sys, yaml; print(yaml.safe_load(open(sys.argv[1]))['build_from']['amd64'])" "$CRATE/build.yaml")" || return 1
    docker_cmd build -q --build-arg "BUILD_FROM=$base" -t "$IMAGE" "$CRATE"
}

expect_http() {
    local url="$1" want_code="$2" want_body="$3" code body
    code="$(curl -s -o "$SMOKE_DIR/body" -w '%{http_code}' "$url")"
    body="$(cat "$SMOKE_DIR/body")"
    if [[ "$code" != "$want_code" || "$body" != "$want_body" ]]; then
        echo "$url: got $code '$body', want $want_code '$want_body'"
        return 1
    fi
}

# Start the image with a throwaway options.json (no backends, no Supervisor) and probe the HTTP API.
http_smoke_test() {
    local port base i
    port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
    base="http://127.0.0.1:$port"
    cat >"$SMOKE_DIR/options.json" <<EOF
{"ha_lan_url":"$base","dinner_bell_media_id":"","ttl_seconds":300,"min_trim_ms":450,"max_trim_ms":1800,
 "fallback_trim_ms":1000,"silence_rms_threshold":450,"api_token":"verify","backends":[]}
EOF
    chmod 755 "$SMOKE_DIR"
    docker_cmd run -d --name "$SMOKE_NAME" -p "127.0.0.1:$port:8080" -v "$SMOKE_DIR:/data:ro" "$IMAGE" >/dev/null || return 1
    for i in $(seq 1 30); do
        curl -s -o /dev/null "$base/clips" && break
        sleep 0.5
    done
    local ok=0
    expect_http "$base/clips" 403 "Forbidden" || ok=1
    expect_http "$base/clips?token=wrong" 403 "Forbidden" || ok=1
    expect_http "$base/clip/latest.wav" 403 "Forbidden" || ok=1
    expect_http "$base/clips?token=verify" 200 '{"clips":[]}' || ok=1
    expect_http "$base/clip/latest.wav?token=verify" 404 "Expired" || ok=1
    expect_http "$base/clip/unknown_fx.wav?token=verify" 404 "Expired" || ok=1
    [[ $ok -eq 0 ]] || docker_cmd logs "$SMOKE_NAME"
    return $ok
}

git_clean_of_untracked() {
    local stray
    stray="$(git -C "$ROOT" status --porcelain --untracked-files=all | grep '^??' || true)"
    [[ -z "$stray" ]] || { echo "$stray"; return 1; }
}

step "rustfmt" cargo fmt --manifest-path "$CRATE/Cargo.toml" --check
step "clippy" cargo clippy --manifest-path "$CRATE/Cargo.toml" --all-targets -- -D warnings
step "debug build" cargo build --manifest-path "$CRATE/Cargo.toml"
step "cargo test" cargo test --manifest-path "$CRATE/Cargo.toml"
step "release build" cargo build --release --manifest-path "$CRATE/Cargo.toml"
step "config.yaml keys" config_keys_match
step "docker build" docker_build
if [[ " ${failed[*]} " == *" docker build "* ]]; then
    echo "FAIL: http smoke test (skipped: no image)"
    failed+=("http smoke test")
else
    step "http smoke test" http_smoke_test
fi
step "git status" git_clean_of_untracked

if [[ ${#failed[@]} -eq 0 ]]; then
    echo "VERIFY: ALL PASS"
else
    echo "VERIFY: FAILED (${failed[*]})"
    exit 1
fi
