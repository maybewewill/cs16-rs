# Parity Ledger

`weights.toml` assigns category weights summing to 100 across all 15 categories (`wire`, `usermsg`, `delta`, `tempents`, `entities`, `weapons`, `movement`, `cvars`, `render`, `sound`, `ui`, `engine`, `bots`, `web`, `mods`). Each `<category>.toml` lists `[[item]]` entries with `id`, `status`, and optional `evidence`.

## Statuses

- `missing`: unimplemented or payload-skipping stub only.
- `implemented`: working implementation without dedicated assertion coverage.
- `tested`: asserted by an automated test named in `evidence`.
- `verified`: compared against retail Steam CS 1.6 (Protocol 48, Build 10210) with a golden-capture test or dated checklist line in `evidence`.

## Commands

```bash
cargo xtask parity                                        # per-category and total score
cargo xtask parity --min 25                               # exit 1 if verified % < 25
cargo xtask parity import-names <category> <dump-file>    # import names as missing
```
