use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunConfig {
    pub polymarket: PolymarketConfig,
    pub weather: WeatherConfig,
    pub strategy: StrategyConfig,
    pub risk: RiskConfig,
    pub live: LiveConfig,
    pub storage: StorageConfig,
    pub reporting: ReportingConfig,
}

impl RunConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.polymarket.gamma_api_url.is_empty(),
            "polymarket.gamma_api_url must be set"
        );
        ensure!(
            !self.polymarket.clob_api_url.is_empty(),
            "polymarket.clob_api_url must be set"
        );
        ensure!(
            !self.polymarket.clob_ws_url.is_empty(),
            "polymarket.clob_ws_url must be set"
        );
        ensure!(
            !self.weather.base_url.is_empty(),
            "weather.base_url must be set"
        );
        ensure!(
            !self.weather.user_agent.is_empty(),
            "weather.user_agent must be set"
        );
        ensure!(
            self.weather.forecast_refresh_sec > 0,
            "weather.forecast_refresh_sec must be > 0"
        );
        ensure!(
            !self.weather.default_cities.is_empty(),
            "weather.default_cities must not be empty"
        );
        ensure!(
            self.strategy.min_edge_bps >= 0,
            "strategy.min_edge_bps must be >= 0"
        );
        ensure!(
            self.risk.max_notional_per_trade_usd > Decimal::ZERO,
            "risk.max_notional_per_trade_usd must be > 0"
        );
        ensure!(
            self.risk.max_daily_loss_usd > Decimal::ZERO,
            "risk.max_daily_loss_usd must be > 0"
        );
        ensure!(
            self.risk.max_total_exposure_usd > Decimal::ZERO,
            "risk.max_total_exposure_usd must be > 0"
        );
        ensure!(
            self.live.max_signal_age_sec > 0,
            "live.max_signal_age_sec must be > 0"
        );
        ensure!(
            self.live.max_orders_per_run > 0,
            "live.max_orders_per_run must be > 0"
        );
        ensure!(
            self.live.min_live_edge_bps > 0,
            "live.min_live_edge_bps must be > 0"
        );
        ensure!(
            self.live.notional_per_order_usd > Decimal::ZERO,
            "live.notional_per_order_usd must be > 0"
        );
        ensure!(
            self.live.min_seconds_to_resolution_daily >= 0,
            "live.min_seconds_to_resolution_daily must be >= 0"
        );
        ensure!(
            self.live.min_seconds_to_resolution_monthly >= 0,
            "live.min_seconds_to_resolution_monthly must be >= 0"
        );
        if !self.live.allowed_cities.is_empty() {
            ensure!(
                self.live
                    .allowed_cities
                    .iter()
                    .all(|city| !city.trim().is_empty()),
                "live.allowed_cities entries must be non-empty"
            );
        }
        if !self.live.allowed_market_prefixes.is_empty() {
            ensure!(
                self.live
                    .allowed_market_prefixes
                    .iter()
                    .all(|prefix| !prefix.trim().is_empty()),
                "live.allowed_market_prefixes entries must be non-empty"
            );
        }
        ensure!(
            self.reporting.live_monitor_interval_sec > 0,
            "reporting.live_monitor_interval_sec must be > 0"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PolymarketConfig {
    pub gamma_api_url: String,
    pub clob_api_url: String,
    pub clob_ws_url: String,
    pub weather_tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WeatherConfig {
    pub base_url: String,
    pub user_agent: String,
    pub default_cities: Vec<String>,
    pub forecast_refresh_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StrategyConfig {
    pub min_edge_bps: i64,
    pub min_price: Decimal,
    pub max_price: Decimal,
    pub source_basis_penalty_bps: i64,
    pub max_open_positions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RiskConfig {
    pub max_notional_per_trade_usd: Decimal,
    pub max_daily_loss_usd: Decimal,
    pub max_total_exposure_usd: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveConfig {
    pub enabled: bool,
    pub emergency_stop: bool,
    pub dry_run: bool,
    pub max_signal_age_sec: i64,
    pub min_live_edge_bps: i64,
    pub max_orders_per_run: usize,
    pub notional_per_order_usd: Decimal,
    pub min_seconds_to_resolution_daily: i64,
    pub min_seconds_to_resolution_monthly: i64,
    pub block_on_unknown_resolution: bool,
    pub allowed_cities: Vec<String>,
    pub allowed_market_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StorageConfig {
    pub run_dir: PathBuf,
    pub snapshot_interval_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportingConfig {
    pub timezone: String,
    pub live_monitor_interval_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContractSpec {
    pub market_slug: String,
    pub question: String,
    pub city: String,
    pub metric: MetricType,
    pub target_period: TargetPeriod,
    pub bracket: Bracket,
    pub settlement_source: String,
    pub settlement_precision: String,
    pub market_probability: Option<f64>,
    pub yes_token_id: Option<String>,
    pub no_token_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TargetPeriod {
    DailyDate { date: String },
    MonthlyYear { year: i32, month: u32 },
    MonthlyName { month: String },
    Unspecified,
}

impl Default for TargetPeriod {
    fn default() -> Self {
        Self::Unspecified
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Bracket {
    pub label: String,
    pub lower_inclusive: Option<f64>,
    pub upper_inclusive: Option<f64>,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MetricType {
    DailyMaxTemperature,
    MonthlyPrecipitation,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Opportunity {
    pub market_slug: String,
    pub fair_probability: Decimal,
    pub market_probability: Decimal,
    pub adjusted_edge_bps: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CityProfile {
    pub city_key: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForecastProbe {
    pub city_key: String,
    pub grid_id: String,
    pub grid_x: i64,
    pub grid_y: i64,
    pub forecast_grid_data_url: String,
    pub observation_stations_url: String,
    pub first_station_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketSnapshot {
    pub fetched_at: DateTime<Utc>,
    pub contracts: Vec<ContractSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketRejection {
    pub fetched_at: DateTime<Utc>,
    pub market_slug: String,
    pub question: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WeatherSnapshot {
    pub fetched_at: DateTime<Utc>,
    pub city_key: String,
    pub grid_id: String,
    pub grid_x: i64,
    pub grid_y: i64,
    pub first_station_id: Option<String>,
    pub max_temperature_unit: Option<String>,
    pub precipitation_unit: Option<String>,
    pub pop_unit: Option<String>,
    pub max_temperature_points: Vec<WeatherSeriesPoint>,
    pub precipitation_points: Vec<WeatherSeriesPoint>,
    pub pop_points: Vec<WeatherSeriesPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WeatherSeriesPoint {
    pub valid_time_start: DateTime<Utc>,
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FairValuePreview {
    pub observed_at: DateTime<Utc>,
    pub market_slug: String,
    pub city: String,
    pub metric: MetricType,
    #[serde(default)]
    pub target_period: TargetPeriod,
    pub recommended_side: String,
    pub signal_value: f64,
    pub signal_unit: String,
    pub fair_probability: f64,
    pub market_probability: f64,
    pub edge_bps: i64,
    pub yes_token_id: Option<String>,
    pub no_token_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PaperTradeEvent {
    pub observed_at: DateTime<Utc>,
    pub market_slug: String,
    pub city: String,
    pub side: String,
    pub stake_usd: f64,
    pub fair_probability: f64,
    pub market_probability: f64,
    pub net_edge_bps: i64,
    #[serde(alias = "expected_pnl_usd")]
    pub expected_edge_capture_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CityPaperSummary {
    pub city: String,
    pub trades: usize,
    #[serde(alias = "expected_pnl_usd")]
    pub expected_edge_capture_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PaperSimulationSummary {
    pub generated_at: DateTime<Utc>,
    pub trades: usize,
    pub total_stake_usd: f64,
    #[serde(alias = "total_expected_pnl_usd")]
    pub total_expected_edge_capture_usd: f64,
    pub average_net_edge_bps: f64,
    #[serde(default)]
    pub settlement_evaluated: bool,
    pub max_total_exposure_usd: f64,
    pub exposure_capped: bool,
    pub by_city: Vec<CityPaperSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveIntent {
    pub observed_at: DateTime<Utc>,
    pub market_slug: String,
    pub city: String,
    #[serde(default)]
    pub target_period: TargetPeriod,
    pub side: String,
    pub token_id: String,
    pub price: Decimal,
    pub notional_usd: Decimal,
    pub net_edge_bps: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveIntentRejection {
    pub observed_at: DateTime<Utc>,
    pub market_slug: String,
    pub city: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveIntentSummary {
    pub generated_at: DateTime<Utc>,
    pub accepted: usize,
    pub rejected: usize,
    pub exposure_usd: Decimal,
    pub emergency_stop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveExecutionRecord {
    pub executed_at: DateTime<Utc>,
    #[serde(default)]
    pub idempotency_key: String,
    pub market_slug: String,
    pub side: String,
    pub price: Decimal,
    pub notional_usd: Decimal,
    pub status: String,
    pub reason: Option<String>,
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveExecutionSummary {
    pub executed_at: DateTime<Utc>,
    pub attempts: usize,
    pub submitted: usize,
    pub blocked: usize,
    pub duplicate_blocked: usize,
    pub enabled: bool,
    pub emergency_stop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RealizedPnlRecord {
    pub evaluated_at: DateTime<Utc>,
    pub market_slug: String,
    pub side: String,
    pub status: String,
    pub entry_price: Decimal,
    pub notional_usd: Decimal,
    pub shares: Option<Decimal>,
    pub settled: bool,
    pub settled_side: Option<String>,
    pub payout_usd: Option<Decimal>,
    pub realized_pnl_usd: Option<Decimal>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RealizedPnlSummary {
    pub generated_at: DateTime<Utc>,
    pub total_records: usize,
    pub eligible_records: usize,
    pub settled_records: usize,
    pub unsettled_records: usize,
    pub skipped_records: usize,
    pub total_notional_usd: Decimal,
    pub settled_notional_usd: Decimal,
    pub total_payout_usd: Decimal,
    pub realized_pnl_usd: Decimal,
    pub realized_roi_bps: i64,
}
