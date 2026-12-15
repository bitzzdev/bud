#!/usr/bin/env bash
set -euo pipefail
umask 077
repo=bitzzzdev/bud
version=${BUD_VERSION:-latest}
minimum_latest=0.4.5
build_from_source=${BUD_BUILD_FROM_SOURCE:-0}
root=${BUD_HOME:-"$HOME/.local/share/bud"}
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

die() { printf '%s\n' "$*" >&2; exit 1; }
channel=
checkout_branch=
if command -v git >/dev/null; then
    checkout_branch=$(git -C "$here" symbolic-ref --quiet --short HEAD 2>/dev/null || true)
fi
case "$#" in
    0)
        if [[ ! -v BUD_VERSION && ! -v BUD_RELEASE_DIR ]]; then
            case "$checkout_branch" in
                dev|pre-prod) channel=$checkout_branch ;;
                '')
                    if command -v git >/dev/null; then
                        tag=$(git -C "$here" describe --tags --exact-match --match 'v[0-9]*' HEAD 2>/dev/null || true)
                        version=${tag:-latest}
                    fi ;;
            esac
        fi ;;
    1)
        [[ $1 == --staging ]] || die 'Usage: bash setup-vps.sh [--staging]'
        [[ ! -v BUD_VERSION && ! -v BUD_RELEASE_DIR ]] || die 'Unset BUD_VERSION and BUD_RELEASE_DIR to install a branch release.'
        channel=pre-prod
        if [[ $checkout_branch == dev ]]; then channel=dev; fi ;;
    *) die 'Usage: bash setup-vps.sh [--staging]' ;;
esac
[[ $(uname -s) == Linux ]] || die 'The VPS installer requires Linux.'
case $(uname -m) in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    i686) arch=i686 ;;
    armv7l|armv8l)
        if [[ -e /lib/ld-linux-armhf.so.3 ]]; then arch=armv7
        elif [[ -e /lib/ld-linux.so.3 ]]; then arch=armv5te
        else arch=; fi ;;
    armv5tel|armv6l)
        if [[ -e /lib/ld-linux.so.3 ]]; then arch=armv5te; else arch=; fi ;;
    ppc|powerpc) arch=powerpc ;;
    ppc64|powerpc64) arch=powerpc64 ;;
    ppc64le|ppc64el|powerpc64le) arch=powerpc64le ;;
    riscv64) arch=riscv64 ;;
    s390x) arch=s390x ;;
    sparc64) arch=sparc64 ;;
    *) arch= ;;
esac
[[ $version == latest || $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][A-Za-z0-9.-]+)?$ ]] || die 'BUD_VERSION must be latest or a release tag such as v0.4.0.'
[[ $build_from_source == 0 || $build_from_source == 1 ]] || die 'BUD_BUILD_FROM_SOURCE must be 0 or 1.'
for tool in openssl tmux curl tar sha256sum python3; do
    command -v "$tool" >/dev/null || die "Install $tool first."
done
mkdir -p "$root"
root=$(cd -- "$root" && pwd -P)
# A distinct, private directory keeps unrelated shell files and sessions out of scope.
[[ -O $root && $root != / && $root != "$HOME" ]] || die 'Choose a dedicated BUD_HOME directory you own.'
chmod 700 "$root"
scratch=$(mktemp -d)
trap 'find "$scratch" -depth -delete' EXIT

channel_tag=
if [[ -n $channel ]]; then
    command -v git >/dev/null || die 'Install Git to use a branch checkout.'
    revision=$(git -C "$here" rev-parse --verify HEAD 2>/dev/null) ||
        die 'Run the branch installer from a BUD Git checkout.'
    version="v$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$here/Cargo.toml" | head -n 1)"
    [[ $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][A-Za-z0-9.-]+)?$ ]] ||
        die 'Cannot read the branch version from Cargo.toml.'
    channel_tag="$channel-$revision"
    printf 'Downloading BUD %s binaries for %.12s (%s).\n' "$channel" "$revision" "$arch"
fi

download_asset() {
    local file=$1
    if [[ -n ${BUD_RELEASE_DIR:-} ]]; then
        [[ -f "$BUD_RELEASE_DIR/$file" ]] || return 4
        cp -- "$BUD_RELEASE_DIR/$file" "$scratch/$file"
        return
    fi
    if [[ -z $channel_tag ]] && command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
        local args=()
        [[ $version == latest ]] || args+=("$version")
        gh release download "${args[@]}" --repo "$repo" --pattern "$file" --output "$scratch/$file" 2>"$scratch/gh-error" && return
    fi
    local ref=${channel_tag:-$version} location code
    if [[ $ref == latest ]]; then location=latest/download; else location="download/$ref"; fi
    code=$(curl -sSL --proto '=https' -w '%{http_code}' -o "$scratch/$file" "https://github.com/$repo/releases/$location/$file") || return 1
    [[ $code == 200 ]] && return 0
    if [[ $code == 404 ]]; then return 4; fi
    return 1
}

verify_archive() {
    local archive=$1
    download_asset "$archive.sha256" || die 'Release archive exists but its checksum could not be obtained.'
    local expected actual
    read -r expected _ < "$scratch/$archive.sha256"
    [[ $expected =~ ^[0-9a-f]{64}$ ]] || die 'Malformed release checksum.'
    actual=$(sha256sum "$scratch/$archive")
    [[ ${actual%% *} == "$expected" ]] || die 'Release checksum mismatch.'
}

install_release() {
    local archive="bud-linux-$arch.tar.gz"
    [[ -n $arch ]] || return 4
    download_asset "$archive" || return "$?"
    verify_archive "$archive"
    mkdir "$scratch/release"
    for member in bud desk.example.toml compose.yaml; do
        tar -xOzf "$scratch/$archive" "$member" > "$scratch/release/$member" || die "Missing release member: $member"
    done
    for member in LICENSE CONTRIBUTIONS.md third-party/xterm.LICENSE third-party/xterm-fit.LICENSE; do
        if tar -tzf "$scratch/$archive" "$member" >/dev/null 2>&1; then
            mkdir -p "$(dirname "$scratch/release/$member")"
            tar -xOzf "$scratch/$archive" "$member" > "$scratch/release/$member" ||
                die "Could not extract release notice: $member"
        fi
    done
    release_version=$(tar -xOzf "$scratch/$archive" bud-version 2>/dev/null) || release_version=
    if [[ -n $channel_tag && v$release_version != "$version" ]]; then
        die "Branch archive version does not match $version."
    fi
    if [[ $version == latest ]]; then
        local lowest
        if [[ ! $release_version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
            printf 'Latest release predates this installer.\n'
            return 4
        fi
        lowest=$(printf '%s\n' "$minimum_latest" "$release_version" | sort -V | head -n 1)
        if [[ $lowest != "$minimum_latest" ]]; then
            printf 'Latest release predates this installer.\n'
            return 4
        fi
    fi
    chmod 700 "$scratch/release/bud"
    payload="$scratch/release"
}

build_source() {
    command -v cargo >/dev/null || die 'No matching release. Install stable Rust with Cargo and rerun.'
    local source="$here"
    if [[ ! -f "$source/Cargo.toml" || $version != latest ]]; then
        local ref=$version
        [[ $version != latest ]] || ref=dev
        source="$scratch/source"
        if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
            gh repo clone "$repo" "$source" -- --branch "$ref" --depth 1
        else
            git clone --branch "$ref" --depth 1 "https://github.com/$repo.git" "$source"
        fi
    fi
    cargo build --locked --release --manifest-path "$source/Cargo.toml" --target-dir "$scratch/target"
    mkdir "$scratch/built"
    install -m 700 "$scratch/target/release/bud" "$scratch/built/bud"
    install -m 600 "$source/desk.example.toml" "$scratch/built/desk.example.toml"
    install -m 600 "$source/deploy/compose.yaml" "$scratch/built/compose.yaml"
    for notice in LICENSE CONTRIBUTIONS.md; do
        if [[ -f "$source/$notice" ]]; then
            install -m 600 "$source/$notice" "$scratch/built/$notice"
        fi
    done
    payload="$scratch/built"
    source_checkout=$source
}

if install_release; then
    printf 'Verified Linux %s release.\n' "$arch"
else
    result=$?
    [[ $result == 4 ]] || die 'Release download failed. Check GitHub authentication or connectivity.'
    if [[ -n $channel_tag ]]; then
        die "No public BUD release for $channel_tag on ${arch:-$(uname -m)}. Check the branch CI run before retrying."
    fi
    if [[ $build_from_source != 1 ]]; then
        die "No compatible BUD release asset for ${arch:-$(uname -m)} ($version). Set BUD_BUILD_FROM_SOURCE=1 to allow a source build."
    fi
    printf 'Matching release unavailable. Building from source.\n'
    build_source
fi

agent_payload=
case "$arch" in
    x86_64|aarch64)
        if [[ -n ${source_checkout:-} && -x "$source_checkout/tools/build-agent.sh" ]]; then
            bash "$source_checkout/tools/build-agent.sh" "$scratch/bud-agent"
            agent_payload="$scratch/bud-agent"
        elif [[ -n ${release_version:-} ]]; then
            version="v$release_version"
            agent_archive="bud-agent-linux-$arch.tar.gz"
            if download_asset "$agent_archive"; then
                verify_archive "$agent_archive"
                tar -xOzf "$scratch/$agent_archive" bud-agent > "$scratch/bud-agent" || die 'BUD Agent is missing from the release archive.'
                tar -xOzf "$scratch/$agent_archive" LICENSE > "$scratch/BUD-AGENT-LICENSE" ||
                    die 'BUD Agent is missing its upstream license notice.'
                chmod 700 "$scratch/bud-agent"
                "$scratch/bud-agent" --help | grep -F 'BUD runtime command line interface' >/dev/null || die 'Invalid BUD Agent executable.'
                agent_payload="$scratch/bud-agent"
            else
                status=$?
                [[ $status == 4 ]] || die 'BUD Agent download failed.'
                if tar -tzf "$scratch/bud-linux-$arch.tar.gz" bud-agent-required >/dev/null 2>&1; then
                    die 'This release is missing its matching BUD Agent archive.'
                fi
            fi
        fi
        ;;
esac

mkdir -p "$root/workspaces" "$root/projects"
if [[ ! -f "$root/desk.toml" ]]; then
    read -r -p 'Owner email: ' owner </dev/tty
    [[ $owner =~ ^[^[:space:]]+@[^[:space:]]+\.[^[:space:]]+$ ]] || die 'Enter a valid email address.'
    python3 - "$payload/desk.example.toml" "$root/desk.toml" "$owner" "$root" <<'PY'
import json, pathlib, sys
template, dest, email, root = sys.argv[1:]
quote = lambda s: json.dumps(s, ensure_ascii=False)
text = pathlib.Path(template).read_text().replace('"owner@example.com"', quote(email))
text = text.replace('# project_root = "/srv/bud-projects"', 'project_root = ' + quote(root + '/projects'))
text = text.replace('"/var/lib/vps-agent-worker/workspaces"', quote(root + '/workspaces'))
import shutil
bwrap = shutil.which("bwrap")
if bwrap and '# [native]' in text:
    text = text.replace('# [native]\n# bubblewrap = "/usr/bin/bwrap"', '[native]\nbubblewrap = ' + quote(bwrap))
with open(dest, "x") as file:
    file.write(text)
PY
fi
if [[ ! -f "$root/runtime.env" ]]; then
    read -r -s -p 'BUD password (12 characters minimum): ' password </dev/tty
    printf '\n'
    read -r -s -p 'Confirm password: ' confirmation </dev/tty
    printf '\n'
    [[ $password == "$confirmation" ]] || die 'Passwords did not match.'
    hash=$(printf '%s' "$password" | "$payload/bud" hash-password) || die 'Could not create password hash.'
    unset password confirmation
    key=$(openssl rand -hex 32)
    if [[ -n ${BUD_DATABASE_URL:-} ]]; then
        database_url=$BUD_DATABASE_URL
        database_mode=external
    else
        database_mode=native
        database_url=$(python3 - "$root" "$(id -un)" <<'PYPG'
from urllib.parse import urlencode, quote
import sys
print("postgresql:///postgres?" + urlencode({"host": sys.argv[1] + "/pgsocket", "user": sys.argv[2]}, quote_via=quote))
PYPG
)
    fi
    {
        printf 'BUD_POSTGRES_MODE=%s\n' "$database_mode"
        printf 'DATABASE_URL=%q\n' "$database_url"
        printf 'BUD_SETTINGS_KEY=%s\n' "$key"
        printf "DESK_PASSWORD_HASH='%s'\n" "$hash"
    } > "$root/runtime.env.new"
    mv -- "$root/runtime.env.new" "$root/runtime.env"
    unset key hash database_url
fi
has_runtime=false
if grep -Eq '^[[:space:]]*\[(agent_runtime|opencode)\]' "$root/desk.toml"; then
    has_runtime=true
fi
if [[ -n $agent_payload ]]; then
    install -m 700 "$agent_payload" "$root/bud-agent.new"
    mv -- "$root/bud-agent.new" "$root/bud-agent"
    if [[ $has_runtime == false ]]; then
        [[ $(id -u) != 0 ]] || die 'Run the managed BUD Agent as an unprivileged user.'
        if [[ ! -f "$root/managed-agent.env" ]]; then
            agent_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
            {
                printf 'AGENT_PORT=%s\n' "$agent_port"
                printf 'BUD_AGENT_PASSWORD=%s\n' "$(openssl rand -hex 32)"
            } > "$root/managed-agent.env.new"
            mv -- "$root/managed-agent.env.new" "$root/managed-agent.env"
        fi
        . "$root/managed-agent.env"
        python3 - "$root" "$AGENT_PORT" <<'PYAGENT'
import json, pathlib, sys
root = pathlib.Path(sys.argv[1])
with (root / "desk.toml").open("a") as config:
    config.write("\n[agent_runtime]\n")
    config.write("url = " + json.dumps("http://127.0.0.1:" + sys.argv[2]) + "\n")
    config.write("project_root = " + json.dumps(str(root / "projects")) + "\n")
PYAGENT
        has_runtime=true
    fi
fi
chmod 600 "$root/runtime.env" "$root/desk.toml"
install -m 700 "$payload/bud" "$root/bud.new"
mv -- "$root/bud.new" "$root/bud"
install -m 600 "$payload/compose.yaml" "$root/compose.yaml"
for notice in LICENSE CONTRIBUTIONS.md third-party/xterm.LICENSE third-party/xterm-fit.LICENSE; do
    if [[ -f "$payload/$notice" ]]; then
        install -D -m 600 "$payload/$notice" "$root/$notice"
    fi
done
if [[ -f "$scratch/BUD-AGENT-LICENSE" ]]; then
    install -m 600 "$scratch/BUD-AGENT-LICENSE" "$root/BUD-AGENT-LICENSE"
fi
cd -- "$root"
socket="bud-$(printf %s "$root" | sha256sum | cut -c1-12)"
mode=$(sed -n 's/^BUD_POSTGRES_MODE=//p' runtime.env)
case "$mode" in
    native)
        [[ $(id -u) != 0 ]] || die 'Run BUD as an unprivileged user. PostgreSQL does not run as root.'
        pgbin=${BUD_PG_BIN:-}
        if [[ -z $pgbin ]] && command -v pg_config >/dev/null; then pgbin=$(pg_config --bindir); fi
        if [[ -z $pgbin ]] && command -v pg_ctl >/dev/null; then pgbin=$(dirname -- "$(command -v pg_ctl)"); fi
        [[ -n $pgbin && -x "$pgbin/pg_ctl" && -x "$pgbin/initdb" ]] ||
            die 'Install the PostgreSQL server tools or set BUD_PG_BIN to their directory.'
        mkdir -p pgsocket
        chmod 700 pgsocket
        if [[ ! -f pgdata/PG_VERSION ]]; then
            "$pgbin/initdb" -D "$root/pgdata" --auth-local=peer --auth-host=reject --no-instructions
            python3 - "$root" <<'PYPG'
import pathlib, sys
root = pathlib.Path(sys.argv[1])
socket = str(root / "pgsocket").replace("\\", "\\\\").replace("'", "''")
with (root / "pgdata" / "postgresql.conf").open("a") as config:
    config.write("\nlisten_addresses = ''\nunix_socket_permissions = 0700\nunix_socket_directories = '" + socket + "'\n")
PYPG
        fi
        if ! "$pgbin/pg_ctl" status -D "$root/pgdata" >/dev/null; then
            "$pgbin/pg_ctl" start -D "$root/pgdata" -l "$root/postgres.log" -w
        fi
        ;;
    external) ;;
    "")
        if grep -q '^POSTGRES_PASSWORD=' runtime.env; then
            command -v docker >/dev/null || die 'This existing installation uses a Docker PostgreSQL database. Start it or migrate its data to a native database.'
            docker compose --project-name bud --env-file runtime.env -f compose.yaml up -d --wait
        fi
        ;;
    *) die 'Invalid BUD_POSTGRES_MODE in runtime.env.' ;;
esac
wait_for_listener_shutdown() {
    local address=$1
    [[ -n $address ]] || return 0
    python3 - "$address" <<'PYWAIT'
import socket, sys, time
host, port = sys.argv[1].rsplit(":", 1)
host = host.strip("[]")
host = {"0.0.0.0": "127.0.0.1", "::": "::1"}.get(host, host)
for _ in range(120):
    try:
        with socket.create_connection((host, int(port)), timeout=.25):
            pass
    except ConnectionRefusedError:
        sys.exit(0)
    time.sleep(.25)
sys.exit("The previous BUD listener did not release " + sys.argv[1])
PYWAIT
}

stop_service() {
    local service=$1 address=${2:-}
    if ! tmux -L "$socket" has-session -t "=$service" 2>/dev/null; then return; fi
    tmux -L "$socket" send-keys -t "=$service:" C-c || true
    if tmux -L "$socket" has-session -t "=$service" 2>/dev/null; then
        tmux -L "$socket" kill-session -t "=$service" || true
    fi
    wait_for_listener_shutdown "$address"
}

for service in web worker server; do
    address=
    if [[ -f "$service.log" ]]; then
        address=$(sed -n 's/^Web API listening on //p' "$service.log" | tail -n 1)
    fi
    stop_service "$service" "$address"
done
if [[ $has_runtime == true && -f managed-agent.env ]]; then
    [[ -x ./bud-agent ]] || die 'The managed BUD Agent binary is missing.'
    . ./managed-agent.env
    mkdir -p agent/data agent/config agent/cache agent/state
    if [[ ! -f agent/config.json ]]; then
        printf '%s\n' '{"update":"disable","permissions":[{"action":"bash","resource":"*","effect":"ask"},{"action":"edit","resource":"*","effect":"ask"},{"action":"external_directory","resource":"*","effect":"ask"}]}' > agent/config.json
    fi
    stop_service agent "127.0.0.1:$AGENT_PORT"
    : > agent.log
    tmux -L "$socket" new-session -d -s agent -c "$root" bash -c '
        exec >> agent.log 2>&1
        set -e
        . ./managed-agent.env
        exec env -i PATH="$PATH" HOME="$HOME" LANG="${LANG:-C.UTF-8}" \
            XDG_DATA_HOME="$PWD/agent/data" XDG_CONFIG_HOME="$PWD/agent/config" \
            XDG_CACHE_HOME="$PWD/agent/cache" XDG_STATE_HOME="$PWD/agent/state" \
            OPENCODE_CONFIG="$PWD/agent/config.json" OPENCODE_PASSWORD="$BUD_AGENT_PASSWORD" \
            "$PWD/bud-agent" serve --hostname 127.0.0.1 --port "$AGENT_PORT"
    '
    for attempt in {1..30}; do
        if printf 'user = "opencode:%s"\n' "$BUD_AGENT_PASSWORD" |
            curl --config - --silent --fail --max-time 2 "http://127.0.0.1:$AGENT_PORT/api/info" >/dev/null; then
            break
        fi
        tmux -L "$socket" has-session -t =agent 2>/dev/null || die "BUD Agent exited. See $root/agent.log."
        [[ $attempt != 30 ]] || die "BUD Agent did not become ready. See $root/agent.log."
        sleep 1
    done
fi
start_service() {
    local service=$1 marker=$2
    local logfile="$root/$service.log"
    : > "$logfile"
    chmod 600 "$logfile"
    tmux -L "$socket" new-session -d -s "$service" -c "$root" bash -c '
        exec >> "$1" 2>&1
        set -e
        set -a
        . ./runtime.env
        if [[ -f ./managed-agent.env ]]; then
            . ./managed-agent.env
            export BUD_AGENT_SELECTED_PROJECTS=1
        fi
        export BUD_AGENT_BIN="$PWD/bud-agent"
        set +a
        export DESK_CONFIG="$PWD/desk.toml"
        if [[ "$2" == server ]]; then
            exec ./bud server --web --tui
        fi
        exec ./bud "$2"
    ' bud-start "$logfile" "$service" || die "Could not launch BUD $service. See $logfile."

    for attempt in {1..30}; do
        if ! tmux -L "$socket" has-session -t "=$service" 2>/dev/null; then
            die "BUD $service exited during startup. See $logfile."
        fi
        if grep -qF "$marker" "$logfile"; then
            return
        fi
        sleep 1
    done
    die "BUD $service did not become ready. See $logfile."
}

if [[ $has_runtime == true ]]; then
    start_service server 'Web API listening on '
    grep -m 1 '^Web API listening on ' "$root/server.log"
else
    start_service web 'Web API listening on '
    start_service worker 'Commander worker started'
    grep -m 1 '^Web API listening on ' "$root/web.log"
fi
printf 'BUD is ready. Use setup-client.sh on your device. Logs are in %s.\n' "$root"
