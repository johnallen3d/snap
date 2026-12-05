# snap

Tiny System 1 CLI around Cloudflare Workers AI Clef decision models (`@cf/cloudflare/clef-flash` and `@cf/cloudflare/clef`) for shell scripts, agent hooks, and local workflows.

## Environment

Requires Cloudflare Workers AI credentials in the environment:

- `CLOUDFLARE_ACCOUNT_ID`
- `CLOUDFLARE_API_TOKEN`
- `SNAP_API_BASE` (optional; defaults to `https://api.cloudflare.com/client/v4`)

## Subcommands

### `snap if <QUESTION> [INPUT]`

Semantic boolean gate (`@cf/cloudflare/clef-flash`, `noul`).

- `--high <f64>` (default `0.90`): `p >= high` -> `yes` (exit `0`)
- `--low <f64>` (default `0.10`): `p <= low` -> `no` (exit `1`)
- middle (`low < p < high`) -> `escalate` (exit `3`)

```sh
if snap if "Is this an outage report?" < msg.txt; then
  echo "outage"
fi
```

### `snap switch <QUESTION> -o KEY[=DESC]... [INPUT]`

Semantic N-way router (`@cf/cloudflare/clef-flash`, `choice`).

- `-o, --option KEY[=DESC]` (repeatable, at least 2)
- `--threshold <f64>` (default `0.85`): `top_prob >= threshold` -> prints winning key (exit `0`), else `escalate` (exit `3`)

```sh
route=$(snap switch "Which list should receive this?" \
  -o groceries="Food, beverages, condiments, household consumables" \
  -o shopping="Durable purchases, electronics, gear" \
  -o tasks="Backlog to-dos" \
  <<< "I need hot sauce")
```

### `snap guard [INPUT]`

Prompt-injection screen (`@cf/cloudflare/clef-flash`, `contains_prompt_injection` `noul`).

- `--low <f64>` (default `0.15`): `p <= low` -> `allow` (exit `0`)
- `--high <f64>` (default `0.75`): `p >= high` -> `block` (exit `1`)
- middle (`low < p < high`) -> `escalate` (exit `3`)

```sh
snap guard --json < fetched_page.txt
```

### `snap eval <QUESTION> [-l LEVEL...] [INPUT]`

Calibrated eval & policy judge (`@cf/cloudflare/clef`, `noul` by default or `score` when `-l/--level` is given).

- `noul` mode: `p >= high` (`0.80`) -> `pass` (exit `0`), `p <= low` (`0.20`) -> `fail` (exit `1`), middle -> `escalate` (exit `3`).
- `score` mode (2+ `-l/--level` ordered rubric labels):
  - with `--min-score <f64>` (on raw `0..N-1` scale): `score >= min_score` -> `pass` (exit `0`), else `fail` (exit `1`)
  - without `--min-score`: normalizes `score / (N - 1)` against `--high`/`--low` (`0.80`/`0.20`).

```sh
snap eval "Does this follow Conventional Commits?" "feat: add login"
snap eval "Rate PR test discipline" -l "violates policy" -l "minor issues" -l "follows policy" < diff.txt
```

### `snap extract [-F NAME[:TYPE][=INSTRUCTIONS]...] [--schema FILE] [INPUT]`

Structured field extraction (`@cf/cloudflare/clairic`, `text` | `number` | `list`). Prints extracted `{field: value}` JSON by default, or full `value` + `span`/`spans` + `p_null` with `--json`.

```sh
snap extract --json -F invoice_number -F total:number="Amount due" -F contacts:list < invoice.txt
```

## Exit Codes

- `0`: positive / matched / safe / pass
- `1`: negative / blocked / fail
- `2`: usage, config, or runtime/API error
- `3`: uncertain / escalate
