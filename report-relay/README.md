# Report relay

A Cloudflare Worker that takes the plugin's crash and bug reports (`POST /report`, JSON from
`crates/plugin/src/crash.rs`) and files them as GitHub issues in `dataO1/mesh-vst`, labelled
`report` plus the kind (`panic`, `native`, `wgpu`, `bug`). A crash with the same signature as an
open issue becomes a comment on it. Reports: <https://github.com/dataO1/mesh-vst/issues?q=label%3Areport>

The plugin never holds a GitHub token. The relay does, as a secret.

## Deploy

Declarative: `nix run .#relay-deploy` deploys the code and sets the Worker secret `GITHUB_TOKEN`
from the sops file `report-relay/secrets.yaml` (age key of neo-16, rule in `.sops.yaml`):

```yaml
github_token: github_pat_...          # fine-grained: dataO1/mesh-vst, Issues read and write
cloudflare_api_token: ...             # optional; without it wrangler uses its own login
```

Edit it with `sops report-relay/secrets.yaml`. Without `cloudflare_api_token`, log in once with
`npx wrangler login`. The relay runs at `https://mesh-vst-reports.datao1.workers.dev`
(`RELAY_URL` in `crates/plugin/src/report.rs`).

## Test

`node --test test/worker.test.js` (also part of `nix flake check`). A real report against the
deployed relay: `MESH_VST_REPORT_URL=https://…/report` while the plugin runs, then SET → report a bug.
