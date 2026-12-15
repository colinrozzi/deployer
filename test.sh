#!/usr/bin/env bash
# test.sh THEATER ROOT_WASM DEPLOYER_WASM CHILDREN_DIR CLIENT [PORT] — the deployer as root's
# child under plain `theater spawn`, against a fake GitHub (python's http.server on loopback),
# with root's real way in (TLS from a throwaway CA, the deployer's key on root's allowlist):
# - its first start makes its key and writes root-key.pub; root refuses it until the key is
#   on the allowlist;
# - a build on `latest` is fetched, checked and deployed (root runs it: package=SHA), and
#   settles as good;
# - a bad build (its init exits) is rolled back to the last good, and never deployed again;
# - latest lines with a bad commit, asset or sha are ignored;
# - a package file cut short is fetched again, not failed at root;
# - no downgrade: `latest` pointed back at a build it replaced, or at one it skipped (never
#   deployed), deploys nothing;
# - after a restart (root's autostart runs the manifest's package) it restores the last good;
# - a rollback that fails (the last good's file gone) holds the child.
# CHILDREN_DIR has child-{stay-0,stay-1,exit-2,stay-3,exit-4,stay-5}.wasm, each different bytes.
# Exits non-zero on the first thing wrong. Needs openssl and python3 on PATH.
set -euo pipefail
theater=$1 root_wasm=$2 deployer_wasm=$3 children=$4 client=$5 port=${6:-7910}
dir=$(mktemp -d)
pid= web=
trap '[ -n "$pid" ] && kill "$pid" 2>/dev/null; [ -n "$web" ] && kill "$web" 2>/dev/null; rm -rf "$dir"' EXIT
fail() { echo "FAIL: $*"; echo "--- theater log:"; cat "$dir/log"; exit 1; }
sha() { sha256sum "$1" | cut -d' ' -f1; }

# --- a CA, root's certificate for testhost, an admin key for checking from outside
mkdir -p "$dir/manifests" "$dir/tls" "$dir/keys" "$dir/deployer" "$dir/www"
chmod 700 "$dir/keys"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 -subj /CN=ca \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign \
  -keyout "$dir/ca.key" -out "$dir/ca.pem" 2>/dev/null
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj /CN=testhost \
  -keyout "$dir/tls/key.pem" -out "$dir/tls/cert.csr" 2>/dev/null
printf 'subjectAltName=DNS:testhost\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' > "$dir/tls/ext"
openssl x509 -req -in "$dir/tls/cert.csr" -CA "$dir/ca.pem" -CAkey "$dir/ca.key" -CAcreateserial -days 2 \
  -extfile "$dir/tls/ext" -out "$dir/tls/cert.pem" 2>/dev/null
pin=$("$client" fingerprint "$dir/tls/cert.pem")
"$client" keygen "$dir/admin.key" > "$dir/admin.pub"
echo "admin $(cat "$dir/admin.pub") admin" > "$dir/allowlist"

# --- the fake GitHub: /colinrozzi/hello/releases/download/main-builds-2/{latest,hello-COMMIT.wasm}, a
# store not named main-builds (follow's STORE), as field-view's
web_port=$((port + 1))
rel=$dir/www/colinrozzi/hello/releases/download/main-builds-2
mkdir -p "$rel"
(cd "$dir/www" && exec python3 -m http.server "$web_port" --bind 127.0.0.1 > "$dir/web.log" 2>&1) &
web=$!
declare -A commit
publish() { # publish MODE: the build of child MODE as main's newest, named by a made-up commit
  local c; c=$(printf '%s' "$1" | sha1sum | cut -d' ' -f1)
  commit[$1]=$c
  install -m 644 "$children/child-$1.wasm" "$rel/hello-$c.wasm"
  echo "$c hello.wasm $(sha "$children/child-$1.wasm")" > "$rel/latest"
}
s0=$(sha "$children/child-stay-0.wasm") s1=$(sha "$children/child-stay-1.wasm") s2=$(sha "$children/child-exit-2.wasm")
s3=$(sha "$children/child-stay-3.wasm") s4=$(sha "$children/child-exit-4.wasm") s5=$(sha "$children/child-stay-5.wasm")

# --- root, its two children (hello, on child-stay-0 by its manifest; the deployer), every grant stated
cat > "$dir/root.toml" <<EOF
name = "root"
version = "0.6.0"
package = "$root_wasm"
initial_state = """
listen=127.0.0.1:$port
host=testhost
manifests=$dir/manifests
allowlist=$dir/allowlist
cert=$dir/tls/cert.pem
packages=$dir/deployer/packages
autostart=hello,deployer
"""

[[handler]]
type = "self"

[[handler]]
type = "tcp"
allowed_listen = ["127.0.0.1:$port"]
allowed_connect = ["127.0.0.1:$port"]

[handler.server_tls]
enabled = true
cert = "$dir/tls/cert.pem"
key = "$dir/tls/key.pem"
auto_handshake = true

[handler.client_tls]
enabled = true
ca_cert = "$dir/ca.pem"
auto_handshake = false

[[handler]]
type = "filesystem"
path = "/"

[permission_policy.file_system]
type = "restrict"
[permission_policy.file_system.config]
read = true
write = true
execute = false
allowed_paths = ["/proc", "/nix/store", "$dir"]
write_paths = ["$dir/deployer"]

[[handler]]
type = "process"
allowed_programs = ["df"]

[[handler]]
type = "random"

[[handler]]
type = "timer"

[[handler]]
type = "keys"
keys = ["deployer-root"]

[[handler]]
type = "http-client"
allowed_hosts = ["127.0.0.1"]

[[handler]]
type = "runtime"

[permission_policy.runtime]
type = "restrict"
config = { inspect = false, mutate = false, children = true }

[[handler]]
type = "lifecycle"
EOF
cat > "$dir/manifests/hello.toml" <<EOF
name = "hello"
version = "0.1.0"
package = "$children/child-stay-0.wasm"
initial_state = "stay"

[[handler]]
type = "self"

[[handler]]
type = "tcp"
allowed_listen = []
allowed_connect = []

[[handler]]
type = "http-client"
allowed_hosts = []

[[handler]]
type = "keys"
keys = []

[permission_policy.file_system]
type = "disallow"

[permission_policy.process]
type = "disallow"

[permission_policy.runtime]
type = "disallow"
EOF
cat > "$dir/manifests/deployer.toml" <<EOF
name = "deployer"
version = "0.1.0"
package = "$deployer_wasm"
initial_state = """
root=127.0.0.1:$port
root_name=testhost
host=testhost
key=deployer-root
as=deployer
dir=$dir/deployer
github=http://127.0.0.1:$web_port
tick_s=1
poll_s=1
settle_s=3
follow hello colinrozzi/hello hello.wasm main-builds-2
"""

[[handler]]
type = "self"

[[handler]]
type = "timer"

[[handler]]
type = "tcp"
allowed_listen = []
allowed_connect = ["127.0.0.1:$port"]

[handler.client_tls]
enabled = true
ca_cert = "$dir/ca.pem"
auto_handshake = false

[[handler]]
type = "http-client"
allowed_hosts = ["127.0.0.1"]

[[handler]]
type = "keys"
keys = ["deployer-root"]

[[handler]]
type = "filesystem"
path = "/"

[permission_policy.file_system]
type = "restrict"
[permission_policy.file_system.config]
read = true
write = true
execute = false
allowed_paths = ["$dir/deployer"]
write_paths = ["$dir/deployer"]

[permission_policy.process]
type = "disallow"

[permission_policy.runtime]
type = "disallow"
EOF

up() {
  : > "$dir/log"
  "$theater" spawn --key-dir "$dir/keys" "$dir/root.toml" >> "$dir/log" 2>&1 &
  pid=$!
  for _ in $(seq 1 60); do
    grep -q "root: listening on 127.0.0.1:$port" "$dir/log" && return 0
    kill -0 "$pid" 2>/dev/null || fail "theater exited before the root listened"
    sleep 0.5
  done
  fail "the root never listened"
}
down() { kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null || true; pid=; }
ask() { "$client" --host testhost --connect "127.0.0.1:$port" --pin "$pin" --key "$dir/admin.key" --as admin "$@" 2>&1 || true; }
wait_for() { # wait_for SECONDS WHAT CMD...: until CMD succeeds
  local n=$1 what=$2; shift 2
  for _ in $(seq 1 $((n * 2))); do "$@" && { echo "ok: $what"; return 0; }; sleep 0.5; done
  echo "--- root list:"; ask list; fail "$what"
}
runs() { ask list | grep -q " hello .* running package=$1\$"; }
logged() { grep -q "$1" "$dir/log"; }

# --- first start: its key made and written; root doesn't know it yet
up
wait_for 20 "its key's public half written" test -s "$dir/deployer/root-key.pub"
wait_for 20 "root refuses it until the allowlist has it" logged "deployer: root not reachable yet: auth: err denied"
down
echo "deployer $(cat "$dir/deployer/root-key.pub") read deploy:hello" >> "$dir/allowlist"

# --- a build on latest: fetched, checked, deployed, settled
publish stay-1
up
wait_for 30 "the first build deployed (root runs it)" runs "$s1"
wait_for 20 "and settled as good" logged "deployer: hello ${s1:0:12} is good"
logged "root: deploy hello $s1 asked by deployer (merge ${commit[stay-1]})" || fail "root's log lacks the deploy's why"
grep -q "^good hello $s1\$" "$dir/deployer/state" || fail "state lacks good hello $s1"

# --- a bad build: rolled back to the last good, never again
publish exit-2
wait_for 30 "a bad build rolled back to the last good" logged "deployer: hello rolled back to ${s1:0:12}"
wait_for 10 "root runs the last good again" runs "$s1"
logged "root: deploy hello $s1 asked by deployer (rollback: " || fail "root's log lacks the rollback's why"
grep -q "^off hello $s2\$" "$dir/deployer/state" || fail "the bad build isn't moved off"
n=$(grep -c "root: deploy hello $s2 " "$dir/log")
sleep 4
[ "$(grep -c "root: deploy hello $s2 " "$dir/log")" = "$n" ] || fail "a failed build was deployed again"
echo "ok: a failed build isn't deployed again"

# --- latest lines it must ignore: a short commit, another asset, a short sha (stay-0's file in place)
c0=$(printf stay-0 | sha1sum | cut -d' ' -f1)
install -m 644 "$children/child-stay-0.wasm" "$rel/hello-$c0.wasm"
{ echo "${c0:0:39} hello.wasm $s0"; echo "$c0 other.wasm $s0"; echo "$c0 hello.wasm ${s0:0:63}"; echo "$c0 hello.wasm $s0 extra"; } > "$rel/latest"
sleep 4
logged "root: deploy hello $s0 " && fail "a bad latest line was deployed"
echo "ok: latest lines with a bad commit, asset or sha are ignored"

# --- a build skipped (its file missing, so never deployed) moves off when latest moves on
c5=$(printf stay-5 | sha1sum | cut -d' ' -f1)
echo "$c5 hello.wasm $s5" > "$rel/latest"
wait_for 20 "a build whose file is missing is skipped" logged "deployer: hello build ${s5:0:12} (${c5:0:12}): .*not found"

# --- a package cut short on disk is fetched again; then a newer good build settles
head -c 1000 "$children/child-stay-3.wasm" > "$dir/deployer/packages/$s3.wasm"
publish stay-3
wait_for 20 "a package cut short is fetched again" logged "deployer: $dir/deployer/packages/$s3.wasm doesn't hash to its name"
wait_for 30 "the next build deployed and settled" logged "deployer: hello ${s3:0:12} is good"
grep -q "^off hello $s5\$" "$dir/deployer/state" || fail "the skipped build isn't moved off"

# --- latest pointed back at the one it replaced, or the one it skipped: no downgrade
grep -q "^off hello $s1\$" "$dir/deployer/state" || fail "the replaced build isn't moved off"
publish stay-1
sleep 4
runs "$s3" || fail "latest pointed back at a replaced build moved the child"
logged "root: deploy hello $s1 asked by deployer (merge" && [ "$(grep -c "root: deploy hello $s1 asked by deployer (merge" "$dir/log")" -gt 1 ] \
  && fail "a replaced build was deployed from latest"
install -m 644 "$children/child-stay-5.wasm" "$rel/hello-$c5.wasm"
echo "$c5 hello.wasm $s5" > "$rel/latest"
sleep 4
logged "root: deploy hello $s5 " && fail "a skipped build was deployed from latest"
runs "$s3" || fail "latest pointed back at a skipped build moved the child"
echo "ok: no downgrade to a build it moved off, deployed or skipped"

# --- a restart: root's autostart runs the manifest's package, the deployer restores the last good
down
up
wait_for 30 "after a restart, the last good restored" runs "$s3"
logged "root: deploy hello $s3 asked by deployer (restore: " || fail "root's log lacks the restore's why"

# --- a rollback that fails holds the child
rm -f "$dir/deployer/packages/$s3.wasm"
publish exit-4
wait_for 30 "a failed rollback holds the child" logged "deployer: hello HELD: the rollback to ${s3:0:12} failed"
grep -q "^held hello\$" "$dir/deployer/state" || fail "held isn't saved"
publish stay-0
sleep 4
logged "root: deploy hello $s0 " && fail "a held child was deployed to"
echo "ok: nothing deployed to a held child"
echo "deployer: all checks passed"
