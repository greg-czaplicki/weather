# Weatherbot Roadmap

## Phase 1 - Data Foundation (Build First)

Goal: ingest and normalize all inputs without trading.

- Implement Polymarket weather market discovery and rules parsing.
- Implement NWS `points -> gridpoints` lookup and forecast grid polling.
- Build a `ContractSpec` model that stores:
  - location
  - metric type (daily max temp, monthly precipitation)
  - bracket boundaries
  - market timezone
  - settlement source and precision
- Persist normalized market snapshots, forecast snapshots, and parser diagnostics.

Exit criteria:

- At least 7 days of stable snapshots for NYC and London.
- No unresolved parser errors for selected markets.
- Reproducible run artifacts in JSONL.

## Phase 2 - Fair Value + Signal Engine

Goal: generate candidate trades from modeled probabilities.

- Build `FairValueEngine` to map weather forecasts to bracket probabilities.
- Add source-basis penalty when signal source differs from settlement source.
- Compute `edge = fair_prob - market_implied_prob` adjusted for fees and slippage.
- Emit only high-confidence opportunities above configurable thresholds.

Exit criteria:

- Deterministic model outputs under fixed replay inputs.
- Opportunity logs with full attribution of assumptions and penalties.

## Phase 3 - Paper Trading + Replay

Goal: execute full strategy loop with simulated orders only.

- Add simulated position book and fill assumptions.
- Add replay command over historical snapshots.
- Add daily and per-market performance reporting.

Exit criteria:

- 100+ paper trades logged.
- Positive expectancy after conservative slippage assumptions.
- No risk-limit breaches in simulation.

## Phase 4 - Live Micro Deployment

Goal: deploy small live trading with hard risk limits.

- Enable authenticated CLOB trading path.
- Keep position size at micro-bets ($1-$3 notional).
- Enforce kill switches: daily loss cap, stale-data halt, heartbeat halt.
- Add operational alerts and restart-safe state recovery.

Current scaffold command:

- `paper-sim` for simulation-only fills
- `replay-paper` for replaying persisted preview artifacts
- `prepare-live` for guarded live intents (still no order placement)
- `execute-live` for safe execution-audit records from prepared intents (submission still simulated)

Exit criteria:

- 14 days of stable uptime.
- All risk controls triggered correctly under synthetic failure tests.
- Manual review confirms trade/rule alignment for every live fill.
