#!/usr/bin/env bash
set -euo pipefail
umask 077
arch=$1
fixture=$(mktemp -d)
export BUD_HOME="$fixture/install"
export BUD_RELEASE_DIR="$fixture/archives"
export BUD_VERSION="v$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)"
socket="bud-$(printf '%s' "$BUD_HOME" | sha256sum | cut -c1-12)"
cleanup() {
    local status=$?
    if [[ $status != 0 ]]; then
        for logfile in "$BUD_HOME"/*.log; do [[ ! -f $logfile ]] || tail -n 35 "$logfile"; done
    fi
    tmux -L "$socket" kill-server 2>/dev/null || true
    if [[ -e "$BUD_HOME/pgdata/postmaster.pid" ]]; then
        "$(pg_config --bindir)/pg_ctl" -D "$BUD_HOME/pgdata" -m fast -w stop
    fi
    find "$fixture" -depth -delete
}
trap cleanup EXIT
mkdir -p "$BUD_HOME" "$BUD_RELEASE_DIR" "$fixture/package"
cp target/release/bud desk.example.toml deploy/compose.yaml "$fixture/package/"
printf '%s\n' "${BUD_VERSION#v}" > "$fixture/package/bud-version"
touch "$fixture/package/bud-agent-required"
tar -C "$fixture/package" -czf "$BUD_RELEASE_DIR/bud-linux-$arch.tar.gz" bud desk.example.toml compose.yaml bud-version bud-agent-required
cp "$RUNNER_TEMP/runtime-release/bud-agent-linux-$arch.tar.gz" "$BUD_RELEASE_DIR/"
(cd "$BUD_RELEASE_DIR"; for file in *.tar.gz; do sha256sum "$file" > "$file.sha256"; done)
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
sed -e "s/127.0.0.1:3210/127.0.0.1:$port/g" \
    -e "s|/var/lib/vps-agent-worker/workspaces|$BUD_HOME/workspaces|g" desk.example.toml > "$BUD_HOME/desk.toml"
hash=$(printf '%s' fixture-install-password | target/release/bud hash-password)
{
    printf 'BUD_POSTGRES_MODE=native\n'
    printf 'DATABASE_URL=%q\n' "host=$BUD_HOME/pgsocket dbname=postgres user=$(id -un)"
    printf "DESK_PASSWORD_HASH='%s'\n" "$hash"
    printf 'BUD_SETTINGS_KEY=%s\n' "$(openssl rand -hex 32)"
} > "$BUD_HOME/runtime.env"
bash setup-vps.sh
test -x "$BUD_HOME/bud-agent"
"$BUD_HOME/bud-agent" --version | grep -F 'bud-agent v'
curl -fsS "http://127.0.0.1:$port/" -o /dev/null
capabilities=$(curl -fsS "http://127.0.0.1:$port/capabilities")
[[ $capabilities == '{"tui":true,"web":true}' || $capabilities == '{"web":true,"tui":true}' ]]
config_checksum=$(sha256sum "$BUD_HOME/desk.toml" "$BUD_HOME/managed-agent.env")
mkdir "$fixture/bin"
export BUD_FIXTURE_ARCHIVES="$BUD_RELEASE_DIR"
export BUD_FIXTURE_REVISION
BUD_FIXTURE_REVISION=$(git rev-parse HEAD)
branch=$(git symbolic-ref --quiet --short HEAD || true)
export BUD_FIXTURE_CHANNEL=pre-prod
if [[ $branch == dev ]]; then BUD_FIXTURE_CHANNEL=dev; fi
export BUD_FIXTURE_REAL_CURL
BUD_FIXTURE_REAL_CURL=$(command -v curl)
cat > "$fixture/bin/curl" <<'CURL'
#!/usr/bin/env bash
set -euo pipefail
if [[ $1 == --config ]]; then exec "$BUD_FIXTURE_REAL_CURL" "$@"; fi
[[ $1 == -sSL && $2 == --proto && $3 == '=https' && $4 == -w &&
   $5 == '%{http_code}' && $6 == -o ]]
url="https://github.com/bitzzzdev/bud/releases/download/$BUD_FIXTURE_CHANNEL-$BUD_FIXTURE_REVISION/"
[[ $8 == "$url"* ]]
arch=$(uname -m)
asset=${8#"$url"}
case "$asset" in
    "bud-linux-$arch.tar.gz"|"bud-linux-$arch.tar.gz.sha256"|\
    "bud-agent-linux-$arch.tar.gz"|"bud-agent-linux-$arch.tar.gz.sha256")
        cp "$BUD_FIXTURE_ARCHIVES/$asset" "$7"
        printf '200' ;;
    *) printf '404' ;;
esac
CURL
chmod 700 "$fixture/bin/curl"
env -u BUD_VERSION -u BUD_RELEASE_DIR PATH="$fixture/bin:$PATH" bash setup-vps.sh --staging
[[ $config_checksum == "$(sha256sum "$BUD_HOME/desk.toml" "$BUD_HOME/managed-agent.env")" ]]
curl -fsS "http://127.0.0.1:$port/" -o /dev/null
