use anyhow::{Context, Result};
use chrono::Utc;
use clap::{Parser, Subcommand};
use polymarket_client_sdk::auth::state::Authenticated;
use polymarket_client_sdk::auth::{LocalSigner, Normal, Signer as _};
use polymarket_client_sdk::clob::types::Side as ClobSide;
use polymarket_client_sdk::clob::{Client as ClobClient, Config as ClobConfig};
use polymarket_client_sdk::types::{Decimal as ClobDecimal, U256 as ClobU256};
use polymarket_client_sdk::{POLYGON, PRIVATE_KEY_VAR};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use weatherbot_domain::{
    CityProfile, ContractSpec, FairValuePreview, ForecastProbe, LiveExecutionRecord,
    LiveExecutionSummary, LiveIntent, MarketRejection, MarketSnapshot, PaperSimulationSummary,
    PaperTradeEvent, RealizedPnlRecord, RealizedPnlSummary, RunConfig, WeatherSeriesPoint,
    WeatherSnapshot,
};
use weatherbot_execution::{
    idempotency_key, intent_allowed, prepare_live_intents, resolution_window_rejection,
};
use weatherbot_polymarket::{MarketResolution, PolymarketClient};
use weatherbot_reporting::{build_paper_simulation, PaperSimConfig};
use weatherbot_storage::JsonlStore;
use weatherbot_strategy::preview_fair_value;
use weatherbot_weather::WeatherClient;

type AuthedClobClient = ClobClient<Authenticated<Normal>>;

const PAPER_FEE_BPS: i64 = 40;
const PAPER_SLIPPAGE_BPS: i64 = 40;

#[derive(Debug, Parser)]
#[command(name = "weatherbot-runner")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    ValidateConfig {
        config: PathBuf,
    },
    PrintRoadmap,
    RunDry {
        config: PathBuf,
    },
    PreviewSignals {
        config: PathBuf,
    },
    PaperSim {
        config: PathBuf,
    },
    LiveSim {
        config: PathBuf,
    },
    LiveSimWatch {
        config: PathBuf,
        #[arg(long, default_value_t = 12)]
        cycles: usize,
        #[arg(long, default_value_t = 300)]
        every_sec: u64,
    },
    TestDrive {
        config: PathBuf,
    },
    ReplayPaper {
        config: PathBuf,
        input: PathBuf,
    },
    PrepareLive {
        config: PathBuf,
    },
    ExecuteLive {
        config: PathBuf,
        input: PathBuf,
    },
    RealizedPnl {
        config: PathBuf,
        input: PathBuf,
    },
}

#[derive(Debug, Deserialize)]
struct JsonlEnvelope<T> {
    payload: T,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        Command::ValidateConfig { config } => {
            let cfg = load_config(&config)?;
            cfg.validate()?;
            info!(path = %config.display(), "config_valid");
        }
        Command::PrintRoadmap => print_roadmap(),
        Command::RunDry { config } => run_dry(config).await?,
        Command::PreviewSignals { config } => run_preview_signals(config).await?,
        Command::PaperSim { config } => run_paper_sim(config).await?,
        Command::LiveSim { config } => run_live_sim(config).await?,
        Command::LiveSimWatch {
            config,
            cycles,
            every_sec,
        } => run_live_sim_watch(config, cycles, every_sec).await?,
        Command::TestDrive { config } => run_test_drive(config).await?,
        Command::ReplayPaper { config, input } => run_replay_paper(config, input).await?,
        Command::PrepareLive { config } => run_prepare_live(config).await?,
        Command::ExecuteLive { config, input } => run_execute_live(config, input).await?,
        Command::RealizedPnl { config, input } => run_realized_pnl(config, input).await?,
    }
    Ok(())
}

async fn run_prepare_live(config_path: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;
    run_prepare_live_with_cfg(&cfg).await?;
    Ok(())
}

async fn run_live_sim(config_path: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;

    let mut sim_cfg = cfg.clone();
    sim_cfg.live.enabled = true;
    sim_cfg.live.emergency_stop = false;
    sim_cfg.live.dry_run = true;
    info!("live_sim_overrides_applied");

    let run_dir = run_prepare_live_with_cfg(&sim_cfg).await?;
    let input = run_dir.join("phase4_live_intents.jsonl");
    run_execute_live_with_cfg(&sim_cfg, input).await
}

async fn run_live_sim_watch(config_path: PathBuf, cycles: usize, every_sec: u64) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;
    if cycles == 0 {
        return Err(anyhow::anyhow!("cycles must be > 0"));
    }
    if every_sec == 0 {
        return Err(anyhow::anyhow!("every_sec must be > 0"));
    }

    let mut sim_cfg = cfg;
    sim_cfg.live.enabled = true;
    sim_cfg.live.emergency_stop = false;
    sim_cfg.live.dry_run = true;
    info!(cycles, every_sec, "live_sim_watch_overrides_applied");

    for cycle in 1..=cycles {
        info!(cycle, cycles, "live_sim_watch_cycle_start");
        let run_dir = run_prepare_live_with_cfg(&sim_cfg).await?;
        let input = run_dir.join("phase4_live_intents.jsonl");
        run_execute_live_with_cfg(&sim_cfg, input).await?;
        info!(cycle, cycles, "live_sim_watch_cycle_complete");

        if cycle < cycles {
            tokio::time::sleep(std::time::Duration::from_secs(every_sec)).await;
        }
    }
    info!(cycles, "live_sim_watch_complete");
    Ok(())
}

async fn run_test_drive(config_path: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;
    info!("test_drive_start");

    run_paper_sim(config_path.clone()).await?;

    let mut sim_cfg = cfg;
    sim_cfg.live.enabled = true;
    sim_cfg.live.emergency_stop = false;
    sim_cfg.live.dry_run = true;
    info!("test_drive_live_sim_overrides_applied");

    let run_dir = run_prepare_live_with_cfg(&sim_cfg).await?;
    let input = run_dir.join("phase4_live_intents.jsonl");
    run_execute_live_with_cfg(&sim_cfg, input).await?;
    info!("test_drive_complete");
    Ok(())
}

async fn run_prepare_live_with_cfg(cfg: &RunConfig) -> Result<PathBuf> {
    let run_dir = prepare_run_dir(&cfg.storage.run_dir)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let (contracts, rejections, weather_snapshots) = collect_phase1_snapshots(&cfg, &store).await?;
    let previews = build_previews(&cfg, &contracts, &weather_snapshots, &store)?;
    let (accepted, rejected, summary) =
        prepare_live_intents(&previews, &cfg.risk, &cfg.live, Utc::now());

    for intent in &accepted {
        store.append("phase4_live_intents.jsonl", "live_intent", intent)?;
    }
    if accepted.is_empty() {
        fs::write(run_dir.join("phase4_live_intents.jsonl"), "")
            .context("creating empty live intent artifact")?;
    }
    for item in &rejected {
        store.append(
            "phase4_live_rejections.jsonl",
            "live_intent_rejection",
            item,
        )?;
    }
    store.append("phase4_live_summary.jsonl", "live_intent_summary", &summary)?;

    info!(
        enabled = cfg.live.enabled,
        emergency_stop = cfg.live.emergency_stop,
        "live_guard_status"
    );
    info!(count = accepted.len(), "live_intent_count");
    info!(count = rejected.len(), "live_rejection_count");
    info!(
        contracts = contracts.len(),
        rejections = rejections.len(),
        previews = previews.len(),
        "live_prepare_inputs"
    );
    Ok(run_dir)
}

async fn run_execute_live(config_path: PathBuf, input: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;
    run_execute_live_with_cfg(&cfg, input).await
}

async fn run_realized_pnl(config_path: PathBuf, input: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;

    let run_dir = resolve_execution_run_dir(&cfg, &input)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let records = read_execution_records_from_jsonl(&input)?;
    let polymarket = PolymarketClient::new(
        cfg.polymarket.gamma_api_url.clone(),
        cfg.polymarket.weather_tag.clone(),
    );
    let mut resolution_cache: HashMap<String, Option<MarketResolution>> = HashMap::new();
    let mut resolution_fetch_failed: HashSet<String> = HashSet::new();
    let mut realized_records = Vec::new();
    let mut total_notional_usd = Decimal::ZERO;
    let mut settled_notional_usd = Decimal::ZERO;
    let mut total_payout_usd = Decimal::ZERO;
    let mut realized_pnl_usd = Decimal::ZERO;
    let mut eligible_records = 0usize;
    let mut settled_records = 0usize;
    let mut unsettled_records = 0usize;
    let mut skipped_records = 0usize;

    for record in records {
        let evaluated_at = Utc::now();
        if !is_submitted_execution_record(&record.status) {
            skipped_records += 1;
            realized_records.push(RealizedPnlRecord {
                evaluated_at,
                market_slug: record.market_slug,
                side: record.side,
                status: record.status,
                entry_price: record.price,
                notional_usd: record.notional_usd,
                shares: None,
                settled: false,
                settled_side: None,
                payout_usd: None,
                realized_pnl_usd: None,
                reason: Some("not_submitted_status".to_string()),
            });
            continue;
        }
        if record.price <= Decimal::ZERO {
            skipped_records += 1;
            realized_records.push(RealizedPnlRecord {
                evaluated_at,
                market_slug: record.market_slug,
                side: record.side,
                status: record.status,
                entry_price: record.price,
                notional_usd: record.notional_usd,
                shares: None,
                settled: false,
                settled_side: None,
                payout_usd: None,
                realized_pnl_usd: None,
                reason: Some("invalid_entry_price".to_string()),
            });
            continue;
        }
        if record.price >= Decimal::ONE {
            skipped_records += 1;
            realized_records.push(RealizedPnlRecord {
                evaluated_at,
                market_slug: record.market_slug,
                side: record.side,
                status: record.status,
                entry_price: record.price,
                notional_usd: record.notional_usd,
                shares: None,
                settled: false,
                settled_side: None,
                payout_usd: None,
                realized_pnl_usd: None,
                reason: Some("entry_price_out_of_range".to_string()),
            });
            continue;
        }
        if record.notional_usd <= Decimal::ZERO {
            skipped_records += 1;
            realized_records.push(RealizedPnlRecord {
                evaluated_at,
                market_slug: record.market_slug,
                side: record.side,
                status: record.status,
                entry_price: record.price,
                notional_usd: record.notional_usd,
                shares: None,
                settled: false,
                settled_side: None,
                payout_usd: None,
                realized_pnl_usd: None,
                reason: Some("invalid_notional".to_string()),
            });
            continue;
        }

        eligible_records += 1;
        total_notional_usd += record.notional_usd;

        if !resolution_cache.contains_key(&record.market_slug) {
            let resolution = match polymarket
                .fetch_market_resolution(&record.market_slug)
                .await
            {
                Ok(value) => value,
                Err(err) => {
                    warn!(
                        market = %record.market_slug,
                        err = %err,
                        "realized_pnl_resolution_fetch_failed"
                    );
                    resolution_fetch_failed.insert(record.market_slug.clone());
                    None
                }
            };
            resolution_cache.insert(record.market_slug.clone(), resolution);
        }
        let resolution = resolution_cache.get(&record.market_slug).cloned().flatten();

        let outcome = if let Some(settlement) = resolution {
            settled_records += 1;
            settled_notional_usd += record.notional_usd;
            let (shares, payout, realized_pnl) = settled_trade_outcome(
                &record.side,
                &settlement.settled_side,
                record.notional_usd,
                record.price,
            );
            total_payout_usd += payout;
            realized_pnl_usd += realized_pnl;
            RealizedPnlRecord {
                evaluated_at,
                market_slug: record.market_slug,
                side: record.side,
                status: record.status,
                entry_price: record.price,
                notional_usd: record.notional_usd,
                shares: Some(shares),
                settled: true,
                settled_side: Some(settlement.settled_side),
                payout_usd: Some(payout),
                realized_pnl_usd: Some(realized_pnl),
                reason: None,
            }
        } else {
            unsettled_records += 1;
            let shares = record.notional_usd / record.price;
            let reason = if resolution_fetch_failed.contains(&record.market_slug) {
                "resolution_fetch_failed"
            } else {
                "market_not_settled"
            };
            RealizedPnlRecord {
                evaluated_at,
                market_slug: record.market_slug,
                side: record.side,
                status: record.status,
                entry_price: record.price,
                notional_usd: record.notional_usd,
                shares: Some(shares),
                settled: false,
                settled_side: None,
                payout_usd: None,
                realized_pnl_usd: None,
                reason: Some(reason.to_string()),
            }
        };

        realized_records.push(outcome);
    }

    for record in &realized_records {
        store.append(
            "phase5_realized_pnl_records.jsonl",
            "realized_pnl_record",
            record,
        )?;
    }

    let realized_roi_bps = if settled_notional_usd > Decimal::ZERO {
        ((realized_pnl_usd / settled_notional_usd) * Decimal::from(10_000i64))
            .round()
            .to_i64()
            .unwrap_or_default()
    } else {
        0
    };

    let summary = RealizedPnlSummary {
        generated_at: Utc::now(),
        total_records: realized_records.len(),
        eligible_records,
        settled_records,
        unsettled_records,
        skipped_records,
        total_notional_usd,
        settled_notional_usd,
        total_payout_usd,
        realized_pnl_usd,
        realized_roi_bps,
    };
    store.append(
        "phase5_realized_pnl_summary.jsonl",
        "realized_pnl_summary",
        &summary,
    )?;

    info!(path = %input.display(), "realized_pnl_input_loaded");
    info!(
        total_records = summary.total_records,
        eligible_records = summary.eligible_records,
        settled_records = summary.settled_records,
        unsettled_records = summary.unsettled_records,
        skipped_records = summary.skipped_records,
        settled_notional_usd = %summary.settled_notional_usd,
        realized_pnl_usd = %summary.realized_pnl_usd,
        realized_roi_bps = summary.realized_roi_bps,
        "realized_pnl_summary"
    );
    Ok(())
}

async fn run_execute_live_with_cfg(cfg: &RunConfig, input: PathBuf) -> Result<()> {
    let run_dir = resolve_execution_run_dir(&cfg, &input)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let intents = read_live_intents_from_jsonl(&input)?;
    let mut seen_idempotency = load_seen_idempotency_keys(&cfg.storage.run_dir)?;
    let has_credentials = std::env::var(PRIVATE_KEY_VAR)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);

    let should_attempt_real_submit =
        cfg.live.enabled && !cfg.live.emergency_stop && !cfg.live.dry_run && has_credentials;

    let authenticated_client: Option<AuthedClobClient> = if should_attempt_real_submit {
        Some(build_authenticated_clob_client(&cfg).await?)
    } else {
        None
    };

    let mut geoblocked = false;
    if let Some(client) = authenticated_client.as_ref() {
        match client.check_geoblock().await {
            Ok(geoblock) => {
                if geoblock.blocked {
                    geoblocked = true;
                    warn!(
                        country = geoblock.country,
                        region = geoblock.region,
                        "live_geoblock_detected"
                    );
                }
            }
            Err(err) => {
                geoblocked = true;
                warn!(err = %err, "live_geoblock_check_failed_blocking_submissions");
            }
        }
    }

    let mut records = Vec::new();
    let mut duplicate_blocked = 0usize;
    let mut execution_slots_used = 0usize;
    for intent in intents {
        let executed_at = Utc::now();
        let idem_key = idempotency_key(&intent);
        let (status, reason, external_id) = if seen_idempotency.contains(&idem_key) {
            duplicate_blocked += 1;
            ("blocked", Some("duplicate_idempotency".to_string()), None)
        } else if !cfg.live.enabled {
            ("blocked", Some("live_disabled".to_string()), None)
        } else if cfg.live.emergency_stop {
            ("blocked", Some("emergency_stop".to_string()), None)
        } else if !intent_allowed(&intent, &cfg.live) {
            ("blocked", Some("allowlist_blocked".to_string()), None)
        } else if geoblocked {
            ("blocked", Some("geoblocked".to_string()), None)
        } else if (executed_at - intent.observed_at).num_seconds() > cfg.live.max_signal_age_sec {
            (
                "blocked",
                Some("stale_signal_at_execution".to_string()),
                None,
            )
        } else if intent.net_edge_bps < cfg.live.min_live_edge_bps {
            (
                "blocked",
                Some("edge_below_threshold_at_execution".to_string()),
                None,
            )
        } else if let Some(reason) =
            resolution_window_rejection(&intent.target_period, executed_at, &cfg.live)
        {
            let execution_reason = if reason == "unknown_resolution_window" {
                "unknown_resolution_window_at_execution"
            } else {
                "near_resolution_window_at_execution"
            };
            ("blocked", Some(execution_reason.to_string()), None)
        } else if execution_slots_used >= cfg.live.max_orders_per_run {
            (
                "blocked",
                Some("max_orders_reached_at_execution".to_string()),
                None,
            )
        } else if intent.notional_usd > cfg.live.notional_per_order_usd {
            (
                "blocked",
                Some("notional_above_live_limit".to_string()),
                None,
            )
        } else if intent.notional_usd > cfg.risk.max_notional_per_trade_usd {
            (
                "blocked",
                Some("notional_above_risk_limit".to_string()),
                None,
            )
        } else if cfg.live.dry_run {
            execution_slots_used += 1;
            (
                "dry_run_submitted",
                Some("dry_run_mode".to_string()),
                Some(idem_key.clone()),
            )
        } else if !has_credentials {
            ("blocked", Some("missing_private_key".to_string()), None)
        } else if intent.token_id.trim().is_empty() {
            ("blocked", Some("missing_token_id".to_string()), None)
        } else {
            match authenticated_client.as_ref() {
                None => (
                    "blocked",
                    Some("missing_authenticated_client".to_string()),
                    None,
                ),
                Some(client) => {
                    execution_slots_used += 1;
                    let submit = submit_live_market_order(client, &intent).await;
                    match submit {
                        Ok(order_id) => ("submitted", None, Some(order_id)),
                        Err(err) => (
                            "blocked",
                            Some(format!("submission_failed:{err}")),
                            Some(idem_key.clone()),
                        ),
                    }
                }
            }
        };

        let record = LiveExecutionRecord {
            executed_at,
            idempotency_key: idem_key.clone(),
            market_slug: intent.market_slug,
            side: intent.side,
            price: intent.price,
            notional_usd: intent.notional_usd,
            status: status.to_string(),
            reason,
            external_id,
        };
        store.append(
            "phase4_execution_records.jsonl",
            "live_execution_record",
            &record,
        )?;
        if should_persist_idempotency(&record.status, record.reason.as_deref()) {
            seen_idempotency.insert(idem_key);
        }
        records.push(record);
    }

    let submitted = records
        .iter()
        .filter(|record| record.status == "submitted" || record.status == "dry_run_submitted")
        .count();
    let blocked = records
        .iter()
        .filter(|record| record.status == "blocked")
        .count();
    let summary = LiveExecutionSummary {
        executed_at: Utc::now(),
        attempts: records.len(),
        submitted,
        blocked,
        duplicate_blocked,
        enabled: cfg.live.enabled,
        emergency_stop: cfg.live.emergency_stop,
    };
    store.append(
        "phase4_execution_summary.jsonl",
        "live_execution_summary",
        &summary,
    )?;

    info!(path = %input.display(), "live_execution_input_loaded");
    info!(
        attempts = summary.attempts,
        submitted = summary.submitted,
        blocked = summary.blocked,
        duplicate_blocked = summary.duplicate_blocked,
        "live_execution_summary"
    );
    Ok(())
}

async fn build_authenticated_clob_client(cfg: &RunConfig) -> Result<AuthedClobClient> {
    let private_key = std::env::var(PRIVATE_KEY_VAR)
        .with_context(|| format!("missing required env var {PRIVATE_KEY_VAR}"))?;
    let signer = LocalSigner::from_str(&private_key)
        .context("invalid private key for polymarket signer")?
        .with_chain_id(Some(POLYGON));
    let client = ClobClient::new(&cfg.polymarket.clob_api_url, ClobConfig::default())
        .context("building clob client")?
        .authentication_builder(&signer)
        .authenticate()
        .await
        .context("authenticating clob client")?;
    Ok(client)
}

async fn submit_live_market_order(
    client: &AuthedClobClient,
    intent: &LiveIntent,
) -> Result<String> {
    let token_id = ClobU256::from_str(&intent.token_id).context("parsing intent token id")?;
    if intent.price <= rust_decimal::Decimal::ZERO {
        return Err(anyhow::anyhow!("intent price must be positive"));
    }
    let size_decimal = intent.notional_usd / intent.price;
    let size = ClobDecimal::from_str(&size_decimal.to_string()).context("parsing limit size")?;
    let limit_price =
        ClobDecimal::from_str(&intent.price.to_string()).context("parsing limit price")?;
    let order = client
        .limit_order()
        .token_id(token_id)
        .size(size)
        .price(limit_price)
        .side(ClobSide::Buy)
        .build()
        .await
        .context("building limit order")?;

    let private_key = std::env::var(PRIVATE_KEY_VAR)
        .with_context(|| format!("missing required env var {PRIVATE_KEY_VAR}"))?;
    let signer = LocalSigner::from_str(&private_key)
        .context("invalid private key for polymarket signer")?
        .with_chain_id(Some(POLYGON));

    let signed_order = client
        .sign(&signer, order)
        .await
        .context("signing live order")?;
    let response = client
        .post_order(signed_order)
        .await
        .context("posting live order")?;
    Ok(response.order_id)
}

fn load_seen_idempotency_keys(run_root: &Path) -> Result<HashSet<String>> {
    let mut keys = HashSet::new();
    if !run_root.exists() {
        return Ok(keys);
    }
    let entries = fs::read_dir(run_root)
        .with_context(|| format!("reading run root {}", run_root.display()))?;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let file = entry.path().join("phase4_execution_records.jsonl");
        if !file.exists() {
            continue;
        }
        let body = fs::read_to_string(&file)
            .with_context(|| format!("reading execution records {}", file.display()))?;
        for line in body.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let envelope = serde_json::from_str::<JsonlEnvelope<LiveExecutionRecord>>(line);
            match envelope {
                Ok(event) => {
                    if !event.payload.idempotency_key.trim().is_empty() {
                        if should_persist_idempotency(
                            &event.payload.status,
                            event.payload.reason.as_deref(),
                        ) {
                            keys.insert(event.payload.idempotency_key);
                        }
                    }
                }
                Err(err) => {
                    warn!(path = %file.display(), err = %err, "execution_record_line_parse_failed");
                }
            }
        }
    }
    Ok(keys)
}

fn should_persist_idempotency(status: &str, reason: Option<&str>) -> bool {
    status == "submitted"
        || status == "dry_run_submitted"
        || reason
            .map(|value| value.starts_with("submission_failed:"))
            .unwrap_or(false)
}

fn resolve_execution_run_dir(cfg: &RunConfig, input: &Path) -> Result<PathBuf> {
    if let Some(parent) = input.parent() {
        if is_path_within_run_root(&cfg.storage.run_dir, parent)? {
            return Ok(parent.to_path_buf());
        }
    }

    let run_dir = prepare_run_dir(&cfg.storage.run_dir)?;
    warn!(
        input = %input.display(),
        run_dir = %run_dir.display(),
        "execute_live_input_outside_run_root_using_new_run_dir"
    );
    Ok(run_dir)
}

fn is_path_within_run_root(run_root: &Path, candidate: &Path) -> Result<bool> {
    let cwd = std::env::current_dir().context("resolving current working directory")?;
    let run_root_abs = if run_root.is_absolute() {
        run_root.to_path_buf()
    } else {
        cwd.join(run_root)
    };
    let candidate_abs = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };

    let run_root_abs = fs::canonicalize(&run_root_abs).unwrap_or(run_root_abs);
    let candidate_abs = fs::canonicalize(&candidate_abs).unwrap_or(candidate_abs);

    let run_root_norm = normalize_absolute_path(&run_root_abs);
    let candidate_norm = normalize_absolute_path(&candidate_abs);
    Ok(candidate_norm.starts_with(&run_root_norm))
}

fn normalize_absolute_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::Normal(value) => normalized.push(value),
        }
    }
    normalized
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .init();
}

fn load_config(path: &PathBuf) -> Result<RunConfig> {
    let cfg = config::Config::builder()
        .add_source(config::File::from(path.as_path()))
        .build()
        .with_context(|| format!("loading config {}", path.display()))?;
    cfg.try_deserialize().context("deserializing run config")
}

async fn run_dry(config_path: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;

    let run_dir = prepare_run_dir(&cfg.storage.run_dir)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let (contracts, rejections, weather_snapshots) = collect_phase1_snapshots(&cfg, &store).await?;

    info!(count = contracts.len(), "dry_discovery_complete");
    info!(count = rejections.len(), "dry_discovery_rejections");
    info!(
        count = weather_snapshots.len(),
        "dry_weather_snapshot_count"
    );
    Ok(())
}

async fn run_preview_signals(config_path: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;

    let run_dir = prepare_run_dir(&cfg.storage.run_dir)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let (contracts, rejections, weather_snapshots) = collect_phase1_snapshots(&cfg, &store).await?;
    let previews = build_previews(&cfg, &contracts, &weather_snapshots, &store)?;

    log_top_previews(&previews);
    info!(count = contracts.len(), "preview_contract_count");
    info!(count = rejections.len(), "preview_rejection_count");
    info!(count = previews.len(), "preview_signal_count");
    Ok(())
}

async fn run_paper_sim(config_path: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;

    let run_dir = prepare_run_dir(&cfg.storage.run_dir)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let (contracts, rejections, weather_snapshots) = collect_phase1_snapshots(&cfg, &store).await?;
    let previews = build_previews(&cfg, &contracts, &weather_snapshots, &store)?;
    let (trades, summary) = execute_paper_simulation(&cfg, &previews, &store)?;

    log_top_previews(&previews);
    log_paper_summary(&summary);
    info!(count = contracts.len(), "paper_contract_count");
    info!(count = rejections.len(), "paper_rejection_count");
    info!(count = previews.len(), "paper_preview_count");
    info!(count = trades.len(), "paper_trade_count");
    Ok(())
}

async fn run_replay_paper(config_path: PathBuf, input: PathBuf) -> Result<()> {
    let cfg = load_config(&config_path)?;
    cfg.validate()?;

    let run_dir = prepare_run_dir(&cfg.storage.run_dir)?;
    let store = JsonlStore::new(&run_dir)?;
    info!(run_dir = %run_dir.display(), "run_dir_prepared");

    let previews = read_previews_from_jsonl(&input)?;
    for preview in &previews {
        store.append("phase2_preview.jsonl", "fair_value_preview", preview)?;
    }

    let (trades, summary) = execute_paper_simulation(&cfg, &previews, &store)?;
    log_paper_summary(&summary);
    info!(path = %input.display(), "replay_source_loaded");
    info!(count = previews.len(), "replay_preview_count");
    info!(count = trades.len(), "replay_trade_count");
    Ok(())
}

fn read_previews_from_jsonl(path: &Path) -> Result<Vec<FairValuePreview>> {
    let body = fs::read_to_string(path)
        .with_context(|| format!("reading replay file {}", path.display()))?;
    let mut previews = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let envelope = serde_json::from_str::<JsonlEnvelope<FairValuePreview>>(line);
        match envelope {
            Ok(event) => previews.push(event.payload),
            Err(err) => warn!(path = %path.display(), err = %err, "replay_line_parse_failed"),
        }
    }
    Ok(previews)
}

fn read_live_intents_from_jsonl(path: &Path) -> Result<Vec<LiveIntent>> {
    if !path.exists() {
        warn!(path = %path.display(), "live_intent_file_missing_treating_as_empty");
        return Ok(Vec::new());
    }
    let body = fs::read_to_string(path)
        .with_context(|| format!("reading live intent file {}", path.display()))?;
    let mut intents = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let envelope = serde_json::from_str::<JsonlEnvelope<LiveIntent>>(line);
        match envelope {
            Ok(event) => intents.push(event.payload),
            Err(err) => warn!(path = %path.display(), err = %err, "live_intent_line_parse_failed"),
        }
    }
    Ok(intents)
}

fn read_execution_records_from_jsonl(path: &Path) -> Result<Vec<LiveExecutionRecord>> {
    if !path.exists() {
        return Err(anyhow::anyhow!(
            "execution record file not found: {}",
            path.display()
        ));
    }
    let body = fs::read_to_string(path)
        .with_context(|| format!("reading execution records file {}", path.display()))?;
    let mut records = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let envelope = serde_json::from_str::<JsonlEnvelope<LiveExecutionRecord>>(line);
        match envelope {
            Ok(event) => records.push(event.payload),
            Err(err) => {
                warn!(path = %path.display(), err = %err, "execution_record_line_parse_failed")
            }
        }
    }
    Ok(records)
}

fn is_submitted_execution_record(status: &str) -> bool {
    status == "submitted" || status == "dry_run_submitted"
}

fn settled_trade_outcome(
    side: &str,
    settled_side: &str,
    notional_usd: Decimal,
    entry_price: Decimal,
) -> (Decimal, Decimal, Decimal) {
    let shares = notional_usd / entry_price;
    let payout = if side.eq_ignore_ascii_case(settled_side) {
        shares
    } else {
        Decimal::ZERO
    };
    let realized_pnl = payout - notional_usd;
    (shares, payout, realized_pnl)
}

fn execute_paper_simulation(
    cfg: &RunConfig,
    previews: &[FairValuePreview],
    store: &JsonlStore,
) -> Result<(Vec<PaperTradeEvent>, PaperSimulationSummary)> {
    let sim_cfg = PaperSimConfig {
        max_trades: cfg.strategy.max_open_positions,
        stake_usd: cfg.risk.max_notional_per_trade_usd.to_f64().unwrap_or(1.0),
        max_total_exposure_usd: cfg.risk.max_total_exposure_usd.to_f64().unwrap_or(50.0),
        fee_bps: PAPER_FEE_BPS,
        slippage_bps: PAPER_SLIPPAGE_BPS,
    };

    let (trades, summary) = build_paper_simulation(previews, &sim_cfg);
    for trade in &trades {
        store.append("phase3_paper_trades.jsonl", "paper_trade", trade)?;
    }
    store.append("phase3_paper_summary.jsonl", "paper_summary", &summary)?;
    Ok((trades, summary))
}

fn log_top_previews(previews: &[FairValuePreview]) {
    let mut sorted = previews.to_vec();
    sorted.sort_by(|a, b| b.edge_bps.cmp(&a.edge_bps));
    for preview in sorted.iter().take(10) {
        info!(
            market = %preview.market_slug,
            city = %preview.city,
            signal_value = preview.signal_value,
            fair_probability = preview.fair_probability,
            market_probability = preview.market_probability,
            edge_bps = preview.edge_bps,
            "preview_signal"
        );
    }
}

fn log_paper_summary(summary: &PaperSimulationSummary) {
    info!(
        trades = summary.trades,
        total_stake_usd = summary.total_stake_usd,
        total_expected_edge_capture_usd = summary.total_expected_edge_capture_usd,
        average_net_edge_bps = summary.average_net_edge_bps,
        settlement_evaluated = summary.settlement_evaluated,
        exposure_capped = summary.exposure_capped,
        "paper_expected_value_summary"
    );
}

fn build_previews(
    cfg: &RunConfig,
    contracts: &[ContractSpec],
    weather_snapshots: &[WeatherSnapshot],
    store: &JsonlStore,
) -> Result<Vec<FairValuePreview>> {
    let weather_by_city = weather_snapshots
        .iter()
        .map(|snapshot| (snapshot.city_key.clone(), snapshot))
        .collect::<HashMap<_, _>>();

    let mut previews = Vec::new();
    for contract in contracts {
        let Some(weather) = weather_by_city.get(&contract.city) else {
            continue;
        };
        if let Some(preview) = preview_fair_value(&cfg.strategy, contract, weather) {
            store.append("phase2_preview.jsonl", "fair_value_preview", &preview)?;
            previews.push(preview);
        }
    }
    Ok(previews)
}

async fn collect_phase1_snapshots(
    cfg: &RunConfig,
    store: &JsonlStore,
) -> Result<(
    Vec<ContractSpec>,
    Vec<MarketRejection>,
    Vec<WeatherSnapshot>,
)> {
    let polymarket = PolymarketClient::new(
        cfg.polymarket.gamma_api_url.clone(),
        cfg.polymarket.weather_tag.clone(),
    );
    let weather = WeatherClient::new(cfg.weather.base_url.clone(), cfg.weather.user_agent.clone())?;

    let (contracts, rejections) = polymarket
        .discover_weather_contracts_with_diagnostics()
        .await?;
    let market_snapshot = MarketSnapshot {
        fetched_at: Utc::now(),
        contracts: contracts.clone(),
    };
    store.append("markets.jsonl", "market_snapshot", &market_snapshot)?;
    for rejection in &rejections {
        store.append("market_rejections.jsonl", "market_rejection", rejection)?;
    }

    let mut weather_snapshots = Vec::new();
    for city_key in &cfg.weather.default_cities {
        let Some(profile) = city_profile(city_key) else {
            warn!(city = %city_key, "unsupported_city_profile");
            continue;
        };
        match fetch_forecast_probe(&weather, &profile).await {
            Ok(probe) => {
                store.append("weather_points.jsonl", "forecast_probe", &probe)?;
                let grid_series = match weather
                    .fetch_grid_series(&probe.forecast_grid_data_url)
                    .await
                {
                    Ok(series) => series,
                    Err(err) => {
                        warn!(city = %city_key, err = %err, "weather_grid_fetch_failed");
                        continue;
                    }
                };
                let weather_snapshot = WeatherSnapshot {
                    fetched_at: Utc::now(),
                    city_key: probe.city_key,
                    grid_id: probe.grid_id,
                    grid_x: probe.grid_x,
                    grid_y: probe.grid_y,
                    first_station_id: probe.first_station_id,
                    max_temperature_unit: grid_series.max_temperature_unit,
                    precipitation_unit: grid_series.precipitation_unit,
                    pop_unit: grid_series.pop_unit,
                    max_temperature_points: grid_series
                        .max_temperature_points
                        .into_iter()
                        .map(|point| WeatherSeriesPoint {
                            valid_time_start: point.valid_time_start,
                            value: point.value,
                        })
                        .collect(),
                    precipitation_points: grid_series
                        .precipitation_points
                        .into_iter()
                        .map(|point| WeatherSeriesPoint {
                            valid_time_start: point.valid_time_start,
                            value: point.value,
                        })
                        .collect(),
                    pop_points: grid_series
                        .pop_points
                        .into_iter()
                        .map(|point| WeatherSeriesPoint {
                            valid_time_start: point.valid_time_start,
                            value: point.value,
                        })
                        .collect(),
                };
                store.append("weather_grid.jsonl", "weather_snapshot", &weather_snapshot)?;
                weather_snapshots.push(weather_snapshot);
                info!(city = %city_key, "dry_weather_lookup_complete");
            }
            Err(err) => {
                warn!(city = %city_key, err = %err, "dry_weather_lookup_failed");
            }
        }
    }

    Ok((contracts, rejections, weather_snapshots))
}

async fn fetch_forecast_probe(
    weather: &WeatherClient,
    profile: &CityProfile,
) -> Result<ForecastProbe> {
    let point = weather
        .lookup_point(profile.latitude, profile.longitude)
        .await?;
    let first_station_id = weather
        .fetch_first_station_id(&point.observation_stations)
        .await?;

    Ok(ForecastProbe {
        city_key: profile.city_key.clone(),
        grid_id: point.grid_id,
        grid_x: point.grid_x,
        grid_y: point.grid_y,
        forecast_grid_data_url: point.forecast_grid_data,
        observation_stations_url: point.observation_stations,
        first_station_id,
    })
}

fn city_profile(city_key: &str) -> Option<CityProfile> {
    match city_key.to_ascii_lowercase().as_str() {
        "nyc" => Some(CityProfile {
            city_key: "nyc".to_string(),
            latitude: 40.7831,
            longitude: -73.9712,
        }),
        "seattle" => Some(CityProfile {
            city_key: "seattle".to_string(),
            latitude: 47.6062,
            longitude: -122.3321,
        }),
        _ => None,
    }
}

fn prepare_run_dir(base_dir: &Path) -> Result<PathBuf> {
    let run_id = Utc::now().format("run-%Y%m%dT%H%M%S%3fZ").to_string();
    let full = base_dir.join(run_id);
    std::fs::create_dir_all(&full)
        .with_context(|| format!("creating run dir {}", full.display()))?;
    Ok(full)
}

fn print_roadmap() {
    println!("Phase 1: Data foundation (market + weather normalization)");
    println!("Phase 2: Fair value + signal engine");
    println!("Phase 3: Paper trading + replay analytics");
    println!("Phase 4: Live micro deployment with strict risk controls");
}

#[cfg(test)]
mod tests {
    use super::{
        is_path_within_run_root, is_submitted_execution_record, settled_trade_outcome,
        should_persist_idempotency,
    };
    use rust_decimal::Decimal;
    use std::path::Path;

    #[test]
    fn idempotency_persists_for_submitted_statuses() {
        assert!(should_persist_idempotency("submitted", None));
        assert!(should_persist_idempotency("dry_run_submitted", None));
    }

    #[test]
    fn idempotency_persists_for_submission_failed_reason() {
        assert!(should_persist_idempotency(
            "blocked",
            Some("submission_failed:timeout")
        ));
    }

    #[test]
    fn idempotency_not_persisted_for_preflight_block_reasons() {
        assert!(!should_persist_idempotency(
            "blocked",
            Some("live_disabled")
        ));
        assert!(!should_persist_idempotency(
            "blocked",
            Some("duplicate_idempotency")
        ));
        assert!(!should_persist_idempotency("blocked", Some("geoblocked")));
    }

    #[test]
    fn run_root_containment_rejects_parent_dir_escape() {
        let run_root = Path::new("runs/current");
        let inside = Path::new("runs/current/run-123/phase4_live_intents.jsonl");
        let escaped = Path::new("runs/current/../outside/phase4_live_intents.jsonl");

        assert!(is_path_within_run_root(run_root, inside).expect("inside path check"));
        assert!(!is_path_within_run_root(run_root, escaped).expect("escaped path check"));
    }

    #[test]
    fn recognizes_submitted_execution_statuses() {
        assert!(is_submitted_execution_record("submitted"));
        assert!(is_submitted_execution_record("dry_run_submitted"));
        assert!(!is_submitted_execution_record("blocked"));
    }

    #[test]
    fn computes_settled_outcome_for_winning_position() {
        let (shares, payout, pnl) =
            settled_trade_outcome("yes", "yes", Decimal::new(1, 0), Decimal::new(25, 2));
        assert_eq!(shares, Decimal::new(4, 0));
        assert_eq!(payout, Decimal::new(4, 0));
        assert_eq!(pnl, Decimal::new(3, 0));
    }

    #[test]
    fn computes_settled_outcome_for_losing_position() {
        let (shares, payout, pnl) =
            settled_trade_outcome("no", "yes", Decimal::new(1, 0), Decimal::new(50, 2));
        assert_eq!(shares, Decimal::new(2, 0));
        assert_eq!(payout, Decimal::ZERO);
        assert_eq!(pnl, Decimal::new(-1, 0));
    }
}
