# VPS Runbook (Netherlands)

## Host Baseline

- Install Rust toolchain and `cargo`.
- Configure `systemd` service for continuous runtime.
- Enable `ufw` and allow SSH only.

## Secrets and Config

- Keep private keys out of git.
- Store runtime secrets in environment variables loaded by `systemd`.
- Keep `config/base.toml` for non-secret strategy/risk config.

## Startup Checks

1. `cargo run -p weatherbot-runner -- validate-config config/base.toml`
2. Confirm outbound access to:
   - `https://gamma-api.polymarket.com`
   - `https://clob.polymarket.com`
   - `https://api.weather.gov`
3. Confirm clock sync (NTP enabled).

## Failure Policy

- Halt trading when weather data or market data is stale.
- Halt trading on repeated auth failures.
- Halt trading on daily loss limit breach.
- Keep `live.emergency_stop=true` by default and only disable after operator checks.
- Use `live.dry_run=true` for canary sessions before any real submission path.
- Restrict `live.allowed_cities` and `live.allowed_market_prefixes` to controlled rollout scope.

## Logging and Recovery

- Persist all events under `runs/current`.
- Rotate logs daily.
- Restart policy: `systemd` `Restart=always` with backoff.
