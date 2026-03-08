# weatherbot

Rust workspace for a Polymarket weather autotrading bot driven by NOAA/NWS forecast signals.

## Design Principle

The bot treats data sources differently:

- NOAA/NWS = trading signal source
- Polymarket market rules = settlement truth source

## Workspace Layout

- `crates/domain`: shared types and config schema
- `crates/polymarket`: market discovery and CLOB adapters
- `crates/weather`: NOAA/NWS ingestion and normalization
- `crates/strategy`: fair-value model and signal scoring
- `crates/execution`: risk gating and order intent construction
- `crates/storage`: JSONL event persistence
- `crates/reporting`: run summaries and diagnostics
- `crates/runner`: CLI entrypoint and orchestration

## Phase Plan

The implementation is split into four phases.

1. Data and contract normalization
2. Pricing and signal engine
3. Paper trading and replay analytics
4. Small live deployment with strict risk controls

Detailed milestones are in `docs/roadmap.md`.

## Quickstart

```bash
cargo run -p weatherbot-runner -- validate-config config/base.toml
cargo run -p weatherbot-runner -- test-drive config/base.toml
cargo run -p weatherbot-runner -- live-sim config/base.toml
cargo run -p weatherbot-runner -- live-sim-watch config/base.toml --cycles 12 --every-sec 300
cargo run -p weatherbot-runner -- print-roadmap
cargo run -p weatherbot-runner -- run-dry config/base.toml
cargo run -p weatherbot-runner -- preview-signals config/base.toml
cargo run -p weatherbot-runner -- paper-sim config/base.toml
# replay from a previous run's phase2_preview.jsonl
cargo run -p weatherbot-runner -- replay-paper config/base.toml runs/current/<run-id>/phase2_preview.jsonl
# prepare guarded live intents (no order placement)
cargo run -p weatherbot-runner -- prepare-live config/base.toml
# consume prepared intents and emit execution records (safe simulated submit)
cargo run -p weatherbot-runner -- execute-live config/base.toml runs/current/<run-id>/phase4_live_intents.jsonl
# compute realized PnL from execution records using market settlement outcomes
cargo run -p weatherbot-runner -- realized-pnl config/base.toml runs/current/<run-id>/phase4_execution_records.jsonl
```

Recommended simple workflows:

- `test-drive`: one command that validates config, runs `paper-sim`, then runs guarded live-path simulation (`prepare-live` + `execute-live` with safe overrides).
- `live-sim`: one command for the closest-to-real operational simulation path with safety overrides (`enabled=true`, `emergency_stop=false`, `dry_run=true`) applied in-memory.
- `live-sim-watch`: repeated live simulation cycles using the same safe overrides. Example `--cycles 12 --every-sec 300` continuously monitors for ~60 minutes.

Paper simulation artifacts under `phase3_paper_*.jsonl` report expected edge capture from forecast-vs-market probability gaps. They do not represent realized settlement PnL, so they should not be aggregated as win rate or realized ROI.

Live safety controls are configured under `[live]` in `config/base.toml`:

- `enabled`, `emergency_stop`, and `dry_run`
- `allowed_cities` and `allowed_market_prefixes` allowlists
- signal age, edge threshold, and per-run order limits
- minimum time-to-resolution cutoffs (daily and monthly) plus unknown-resolution blocking
- cross-run idempotency replay protection in `execute-live`

Realized PnL artifacts:

- `phase5_realized_pnl_records.jsonl`: per-order settlement status, payout, and realized PnL
- `phase5_realized_pnl_summary.jsonl`: aggregate realized PnL and ROI (bps) over settled orders only
