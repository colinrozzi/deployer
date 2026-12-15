# deployer

Ships a merge to main onto a host's children, within about a minute, without
a host PR, while every grant stays the host's. A Rust actor on plain
[Theater](https://github.com/colinrozzi/theater), one of
[root](https://github.com/colinrozzi/root)'s children. The design, its review
(lux) and the trade colin accepted are host's
[docs/0354-deployer.md](https://github.com/colinrozzi/host/blob/main/docs/0354-deployer.md)
(experiment 0354).

## What it does

For each child it follows, each `poll_s` it reads the repo's
`https://github.com/OWNER/REPO/releases/download/STORE/latest` (STORE is the
repo's standing release, `main-builds` unless its follow line names another,
as field-view's `main-builds-2`): one line
per artifact, `<commit> <ASSET> <sha256>`, which the repo's `publish` workflow
moves forward after every green build of main. A build the child hasn't run
it downloads (`<stem>-<commit>.wasm`), checks against that sha256, and keeps
in `<dir>/packages/<sha256>.wasm`. Then it asks root, over root's way in with
its own key, to `deploy CHILD SHA256`: root reads that file, hashes it
itself, and starts the child from the host's reviewed manifest on the bytes it
hashed. Only the bytes come from here.

- **One deploy at a time**, across all children. A newer build for a child
  replaces one still queued (coalescing).
- **Watched for `settle_s`** (300 s). If the child's start fails, or it dies
  or stops within that time, it rolls back: `deploy CHILD <last good>`, or
  `deploy CHILD manifest` (the host's pin) when there is none. The failed
  build is never deployed again, to that child or any other on the same
  artifact; the next merge fixes forward. Settled, the build is the child's
  last good.
- **A failed rollback holds the child**: nothing more is deployed to it until
  a person acts (removes the `held` line from `<dir>/state` and restarts it,
  or fixes it by host PR).
- **No downgrades** (lux): a build a child has moved off is never taken from
  `latest` again: one replaced by a newer good one, one that failed, the one
  it ran when the deployer started, and every one `latest` named before it
  named another, deployed or not (a build coalescing skipped, or one from
  before the deployer). So `latest` can only take a child forward. The way
  back is its own rollback.
- **A package already on disk is hashed again** before use: one cut short by
  a crash is fetched again, not failed at root.
- **A child a person stopped** (root answers `err NAME is stopped`) is left
  alone for ten minutes at a time; its build is neither failed nor moved off.
- **After a restart** of root (whose autostart starts each child on its
  manifest's package), it deploys each child's last good again.
- **Its reasons** go into root's log as the WHY of each deploy (`merge
  <commit>`, `rollback: died within 300 s (<sha>)`, `restore: ...`), and into
  its own.

**What it doesn't catch:** a build that runs but misbehaves. It rolls back only
when the child dies or fails to start within `settle_s` (colin's scope,
experiment 0354). A loop that never dies, like 0350's wipe loop, or a child
that dies after `settle_s`, is not seen.

## Config

Its manifest's `initial_state`, written by the host from reviewed config:

```
root=127.0.0.1:7900              root's way in; TLS is upgraded after connect
root_name=server2.colinrozzi.com the name root's certificate is verified for (client_tls)
host=server2                     the host name root signs challenges for
key=deployer-root                its key in the key handler; made on first start
as=deployer                      its name in root's allowlist
dir=/var/lib/host/deployer       packages/ (root reads it), state, root-key.pub
poll_s=60                        how often it reads latest
settle_s=300                     how long a deploy is watched
follow viewer-private colinrozzi/field-view field-viewer.wasm main-builds-2
follow tree-private colinrozzi/tree-view tree-view.wasm
```

`github=` (default `https://github.com`) and `tick_s=` (default 10) are for
tests. It refuses to follow its own name. Its key is made on its first start,
and its public half written to `<dir>/root-key.pub`; until a host PR puts that
on root's allowlist (`deployer <key> read deploy:CHILD...`), root refuses it and
it deploys nothing.

`<dir>/state` has `good CHILD SHA`, `off CHILD SHA`, `latest CHILD SHA` and
`held CHILD` lines.

Until its key is on root's allowlist, it tries root once a minute, below
root's 5 failed auths a minute from one address.

## Its grants

- **http-client** to github.com and release-assets.githubusercontent.com (the
  download's redirect). Theater's http-client checks `allowed_hosts` only on
  the first URL, and has no body cap or timeout yet: experiment 0355, to land
  before this goes live.
- **tcp:** connect to root's way in only; no listener. `client_tls` with
  `auto_handshake = false`, so it upgrades with `root_name`.
- **keys:** its own key only.
- **filesystem:** read-write its own directory only.
- **timer**; nothing else (no runtime, process or messages).

## Tests

`nix build .#checks.x86_64-linux.default` runs `test.sh`: the deployer as
root's child (root 0.6.0 and the theater host pins), under plain `theater
spawn`, against a fake GitHub on loopback and root's real way in (a throwaway
CA):

- its first start makes its key and writes `root-key.pub`, and root refuses it
  until the key is on the allowlist;
- a build on `latest` is fetched, checked, deployed (`list` says
  `package=SHA`) and settles as good, with the merge in root's log;
- a bad build (its init exits) is rolled back to the last good and never
  deployed again;
- `latest` lines with a bad commit, asset or sha are ignored;
- a package file cut short is fetched again;
- `latest` pointed back at a build it replaced, or at one it skipped (its
  file missing, so never deployed), deploys nothing;
- after a restart, the last good is restored;
- a rollback that fails (the last good's file gone) holds the child, and
  nothing more is deployed to it.

CI runs it on every PR and on main.
