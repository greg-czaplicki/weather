# Architecture

## Runtime Loop

The runner uses an event loop with three streams:

- market stream: Polymarket discovery/book updates
- weather stream: NOAA/NWS forecast updates
- timers: reconciliation, heartbeat, and persistence checkpoints

## Core Data Models

- `ContractSpec`: canonical weather contract definition extracted from market rules
- `ForecastSnapshot`: normalized weather signal payload with timestamp and provenance
- `PriceSnapshot`: best bid/ask and implied probabilities per bracket
- `Opportunity`: fully-attributed edge candidate

## Data Source Separation

- signal source: NOAA/NWS forecast grid and observations
- settlement source: market-specific resolution source defined by Polymarket rules

The strategy layer applies a source-basis penalty whenever these diverge.

## Reliability Controls

- stale data guardrails for both weather and market feeds
- hard risk limits before order intent generation
- append-only JSONL logs for postmortem and replay
