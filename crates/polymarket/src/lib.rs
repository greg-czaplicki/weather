use anyhow::{Context, Result};
use chrono::NaiveDate;
use chrono::Utc;
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use weatherbot_domain::{Bracket, ContractSpec, MarketRejection, MetricType, TargetPeriod};

#[derive(Clone, Debug)]
pub struct PolymarketClient {
    client: Client,
    gamma_base_url: String,
    weather_tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketResolution {
    pub market_slug: String,
    pub settled_side: String,
}

impl PolymarketClient {
    pub fn new(gamma_base_url: impl Into<String>, weather_tag: impl Into<String>) -> Self {
        Self {
            client: Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("polymarket reqwest client should build"),
            gamma_base_url: gamma_base_url.into(),
            weather_tag: weather_tag.into(),
        }
    }

    pub async fn discover_weather_contracts(&self) -> Result<Vec<ContractSpec>> {
        let (contracts, _) = self.discover_weather_contracts_with_diagnostics().await?;
        Ok(contracts)
    }

    pub async fn discover_weather_contracts_with_diagnostics(
        &self,
    ) -> Result<(Vec<ContractSpec>, Vec<MarketRejection>)> {
        let mut offset = 0usize;
        let mut contracts = Vec::new();
        let mut rejections = Vec::new();
        loop {
            let page = self.fetch_markets_page(offset).await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            for market in page {
                if !market.is_open() || !market.looks_weather(&self.weather_tag) {
                    continue;
                }
                match market.into_contract_spec() {
                    Ok(spec) => contracts.push(spec),
                    Err(reject) => rejections.push(reject),
                }
            }
            if page_len < 200 {
                break;
            }
            offset += page_len;
            if contracts.len() >= 400 {
                break;
            }
        }
        Ok((contracts, rejections))
    }

    async fn fetch_markets_page(&self, offset: usize) -> Result<Vec<GammaMarket>> {
        let url = format!(
            "{}/markets?active=true&closed=false&limit=200&offset={offset}",
            self.gamma_base_url.trim_end_matches('/')
        );
        self.client
            .get(url)
            .send()
            .await
            .context("requesting gamma markets")?
            .error_for_status()
            .context("gamma markets returned error status")?
            .json::<Vec<GammaMarket>>()
            .await
            .context("decoding gamma market response")
    }

    pub async fn fetch_market_resolution(&self, slug: &str) -> Result<Option<MarketResolution>> {
        let url = format!("{}/markets", self.gamma_base_url.trim_end_matches('/'));
        let markets = self
            .client
            .get(url)
            .query(&[("slug", slug), ("limit", "25")])
            .send()
            .await
            .context("requesting gamma market by slug")?
            .error_for_status()
            .context("gamma market by slug returned error status")?
            .json::<Vec<GammaMarket>>()
            .await
            .context("decoding gamma market by slug response")?;

        Ok(markets.into_iter().find_map(|market| {
            if market.slug != slug {
                return None;
            }
            let settled_side = market.infer_settled_side()?;
            Some(MarketResolution {
                market_slug: market.slug,
                settled_side,
            })
        }))
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GammaMarket {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    question: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    rules: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default, rename = "acceptingOrders")]
    accepting_orders: bool,
    #[serde(default)]
    tags: Vec<GammaTag>,
    #[serde(default, rename = "outcomePrices")]
    outcome_prices: Option<Value>,
    #[serde(default)]
    outcomes: Option<Value>,
    #[serde(default, rename = "clobTokenIds")]
    clob_token_ids: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct GammaTag {
    #[serde(default)]
    label: String,
    #[serde(default)]
    slug: String,
}

impl GammaMarket {
    fn is_open(&self) -> bool {
        self.active && !self.closed && !self.archived && self.accepting_orders
    }

    fn looks_weather(&self, weather_tag: &str) -> bool {
        let haystack = format!(
            "{} {} {} {}",
            self.slug.to_ascii_lowercase(),
            self.question.to_ascii_lowercase(),
            self.description.to_ascii_lowercase(),
            self.rules.to_ascii_lowercase()
        );
        if haystack.contains("temperature")
            || haystack.contains("precipitation")
            || haystack.contains("weather")
        {
            return true;
        }
        let target = weather_tag.to_ascii_lowercase();
        self.tags.iter().any(|tag| {
            tag.label.to_ascii_lowercase() == target || tag.slug.to_ascii_lowercase() == target
        })
    }

    fn into_contract_spec(self) -> std::result::Result<ContractSpec, MarketRejection> {
        let text = format!("{} {} {}", self.question, self.description, self.rules);
        let metric = infer_metric(&text).ok_or_else(|| self.reject("metric_parse_failed"))?;
        let city = infer_city(&text, &self.slug).ok_or_else(|| self.reject("city_parse_failed"))?;
        let settlement_source = infer_settlement_source(&text);
        let settlement_precision = infer_settlement_precision(&text);
        let bracket = infer_bracket(&self.question, &self.slug, &metric);
        let target_period = infer_target_period(&self.question, &self.slug);
        let market_probability = infer_market_probability(&self);
        let (yes_token_id, no_token_id) = infer_token_ids(&self);

        Ok(ContractSpec {
            market_slug: self.slug,
            question: self.question,
            city,
            metric,
            target_period,
            bracket,
            settlement_source,
            settlement_precision,
            market_probability,
            yes_token_id,
            no_token_id,
        })
    }

    fn reject(&self, reason: &str) -> MarketRejection {
        MarketRejection {
            fetched_at: Utc::now(),
            market_slug: self.slug.clone(),
            question: self.question.clone(),
            reason: reason.to_string(),
        }
    }

    fn infer_settled_side(&self) -> Option<String> {
        if !self.closed {
            return None;
        }
        let prices = parse_outcome_prices(self.outcome_prices.as_ref()?);
        let outcomes = self
            .outcomes
            .as_ref()
            .map(parse_string_array)
            .unwrap_or_default();
        if prices.is_empty() || outcomes.is_empty() {
            return None;
        }
        for (idx, outcome) in outcomes.iter().enumerate() {
            let price = prices
                .get(idx)
                .and_then(|value| value.parse::<f64>().ok())
                .unwrap_or_default();
            if price >= 0.999 {
                let normalized = outcome.to_ascii_lowercase();
                if normalized == "yes" || normalized == "no" {
                    return Some(normalized);
                }
            }
        }
        None
    }
}

fn infer_market_probability(market: &GammaMarket) -> Option<f64> {
    let parsed_prices = parse_outcome_prices(market.outcome_prices.as_ref()?);
    let parsed_outcomes = market
        .outcomes
        .as_ref()
        .map(parse_string_array)
        .unwrap_or_default();

    for (idx, outcome) in parsed_outcomes.iter().enumerate() {
        if outcome.eq_ignore_ascii_case("yes") {
            return parsed_prices
                .get(idx)
                .and_then(|value| value.parse::<f64>().ok());
        }
    }

    parsed_prices
        .first()
        .and_then(|value| value.parse::<f64>().ok())
}

fn parse_outcome_prices(value: &Value) -> Vec<String> {
    parse_string_array(value)
}

fn parse_string_array(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .map(ToString::to_string)
                    .or_else(|| item.as_f64().map(|number| number.to_string()))
            })
            .collect(),
        Value::String(raw) => serde_json::from_str::<Vec<String>>(raw).unwrap_or_else(|_| {
            serde_json::from_str::<Vec<f64>>(raw)
                .map(|values| {
                    values
                        .into_iter()
                        .map(|number| number.to_string())
                        .collect()
                })
                .unwrap_or_default()
        }),
        _ => Vec::new(),
    }
}

fn infer_token_ids(market: &GammaMarket) -> (Option<String>, Option<String>) {
    let outcomes = market
        .outcomes
        .as_ref()
        .map(parse_string_array)
        .unwrap_or_default();
    let token_ids = market
        .clob_token_ids
        .as_ref()
        .map(parse_string_array)
        .unwrap_or_default();
    if token_ids.is_empty() {
        return (None, None);
    }

    let mut yes = None;
    let mut no = None;
    for (idx, outcome) in outcomes.iter().enumerate() {
        if let Some(token_id) = token_ids.get(idx) {
            match outcome.to_ascii_lowercase().as_str() {
                "yes" => yes = Some(token_id.clone()),
                "no" => no = Some(token_id.clone()),
                _ => {}
            }
        }
    }

    if yes.is_none() {
        yes = token_ids.first().cloned();
    }
    if no.is_none() {
        no = token_ids.get(1).cloned();
    }
    (yes, no)
}

fn infer_metric(text: &str) -> Option<MetricType> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("highest temperature") || lower.contains("temperature") {
        return Some(MetricType::DailyMaxTemperature);
    }
    if lower.contains("precipitation") || lower.contains("inches") {
        return Some(MetricType::MonthlyPrecipitation);
    }
    None
}

fn infer_city(text: &str, slug: &str) -> Option<String> {
    let lower = format!(
        "{} {}",
        text.to_ascii_lowercase(),
        slug.to_ascii_lowercase()
    );
    if lower.contains("new york") || lower.contains("nyc") || lower.contains("laguardia") {
        return Some("nyc".to_string());
    }
    if lower.contains("london") || lower.contains("eglc") {
        return Some("london".to_string());
    }
    if lower.contains("seattle") {
        return Some("seattle".to_string());
    }
    None
}

fn infer_settlement_source(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.contains("wunderground") || lower.contains("weather underground") {
        return "weather_underground".to_string();
    }
    if lower.contains("noaa") {
        return "noaa".to_string();
    }
    "unknown".to_string()
}

fn infer_settlement_precision(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.contains("2 decimal") {
        return "2dp".to_string();
    }
    if lower.contains("whole degrees") || lower.contains("whole degree") {
        return "whole_degree".to_string();
    }
    "unspecified".to_string()
}

fn infer_bracket(question: &str, slug: &str, metric: &MetricType) -> Bracket {
    let range = Regex::new(r#"(?i)(\d+(?:\.\d+)?)\s*-\s*(\d+(?:\.\d+)?)(?:\s*([a-z°"']+))?"#)
        .expect("valid range regex");
    if let Some(capture) = range.captures(question) {
        let lower = capture.get(1).and_then(|v| v.as_str().parse::<f64>().ok());
        let upper = capture.get(2).and_then(|v| v.as_str().parse::<f64>().ok());
        let unit = capture
            .get(3)
            .map(|v| v.as_str().to_ascii_lowercase())
            .unwrap_or_else(|| default_metric_unit(metric).to_string());
        return Bracket {
            label: capture
                .get(0)
                .map(|v| v.as_str().trim().to_string())
                .unwrap_or_else(|| "unspecified".to_string()),
            lower_inclusive: lower,
            upper_inclusive: upper,
            unit,
        };
    }

    let between = Regex::new(r"(?i)between\s+(\d+(?:\.\d+)?)\s+and\s+(\d+(?:\.\d+)?)")
        .expect("valid between regex");
    if let Some(capture) = between.captures(question) {
        let lower = capture.get(1).and_then(|v| v.as_str().parse::<f64>().ok());
        let upper = capture.get(2).and_then(|v| v.as_str().parse::<f64>().ok());
        return Bracket {
            label: capture
                .get(0)
                .map(|v| v.as_str().trim().to_string())
                .unwrap_or_else(|| "unspecified".to_string()),
            lower_inclusive: lower,
            upper_inclusive: upper,
            unit: default_metric_unit(metric).to_string(),
        };
    }

    let threshold = Regex::new(r"(?i)(above|below|less than|more than)\s+(\d+(?:\.\d+)?)")
        .expect("valid threshold regex");
    if let Some(capture) = threshold.captures(question) {
        let value = capture.get(2).and_then(|v| v.as_str().parse::<f64>().ok());
        let direction = capture
            .get(1)
            .map(|v| v.as_str().to_ascii_lowercase())
            .unwrap_or_default();
        let (lower, upper) = if direction.contains("above") || direction.contains("more") {
            (value, None)
        } else {
            (None, value)
        };
        return Bracket {
            label: capture
                .get(0)
                .map(|v| v.as_str().trim().to_string())
                .unwrap_or_else(|| "unspecified".to_string()),
            lower_inclusive: lower,
            upper_inclusive: upper,
            unit: default_metric_unit(metric).to_string(),
        };
    }

    let compact_threshold =
        Regex::new(r"(?i)(\d+(?:\.\d+)?)(?:f|c)?\s*(forbelow|forhigher|orbelow|orhigher)")
            .expect("valid compact threshold regex");
    if let Some(capture) = compact_threshold.captures(question) {
        if let Some(bracket) = compact_threshold_to_bracket(&capture, metric) {
            return bracket;
        }
    }
    if let Some(capture) = compact_threshold.captures(slug) {
        if let Some(bracket) = compact_threshold_to_bracket(&capture, metric) {
            return bracket;
        }
    }

    Bracket {
        label: slug.replace('-', " "),
        lower_inclusive: None,
        upper_inclusive: None,
        unit: default_metric_unit(metric).to_string(),
    }
}

fn default_metric_unit(metric: &MetricType) -> &'static str {
    match metric {
        MetricType::DailyMaxTemperature => "f",
        MetricType::MonthlyPrecipitation => "inch",
    }
}

fn compact_threshold_to_bracket(
    capture: &regex::Captures<'_>,
    metric: &MetricType,
) -> Option<Bracket> {
    let value = capture.get(1)?.as_str().parse::<f64>().ok()?;
    let mode = capture.get(2)?.as_str().to_ascii_lowercase();
    let (lower, upper) = if mode.contains("higher") {
        (Some(value), None)
    } else {
        (None, Some(value))
    };
    Some(Bracket {
        label: capture.get(0)?.as_str().to_string(),
        lower_inclusive: lower,
        upper_inclusive: upper,
        unit: default_metric_unit(metric).to_string(),
    })
}

fn infer_target_period(question: &str, slug: &str) -> TargetPeriod {
    let lower_slug = slug.to_ascii_lowercase();
    let lower_question = question.to_ascii_lowercase();

    let daily_slug =
        Regex::new(r"(?i)on-([a-z]+)-([0-9]{1,2})-([0-9]{4})").expect("valid daily slug regex");
    if let Some(capture) = daily_slug.captures(&lower_slug) {
        if let Some(period) = build_daily_period(&capture) {
            return period;
        }
    }

    let daily_question = Regex::new(r"(?i)on\s+([a-z]+)\s+([0-9]{1,2})(?:,\s*([0-9]{4}))?")
        .expect("valid daily question regex");
    if let Some(capture) = daily_question.captures(&lower_question) {
        if let Some(period) = build_daily_period(&capture) {
            return period;
        }
    }

    let month_token = "(january|february|march|april|may|june|july|august|september|october|november|december|jan|feb|mar|apr|jun|jul|aug|sep|sept|oct|nov|dec)";
    let monthly_slug = Regex::new(&format!(r"(?i)in-{}(?:-([0-9]{{4}}))?", month_token))
        .expect("valid monthly slug regex");
    if let Some(period) = monthly_slug
        .captures_iter(&lower_slug)
        .find_map(month_capture_to_period)
    {
        return period;
    }

    let monthly_question = Regex::new(&format!(r"(?i)in\s+{}(?:\s+([0-9]{{4}}))?", month_token))
        .expect("valid monthly question regex");
    if let Some(period) = monthly_question
        .captures_iter(&lower_question)
        .find_map(month_capture_to_period)
    {
        return period;
    }

    TargetPeriod::Unspecified
}

fn build_daily_period(capture: &regex::Captures<'_>) -> Option<TargetPeriod> {
    let month_name = capture.get(1)?.as_str();
    let day = capture.get(2)?.as_str().parse::<u32>().ok()?;
    let year = capture.get(3)?.as_str().parse::<i32>().ok()?;
    let month = month_to_number(month_name)?;
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    Some(TargetPeriod::DailyDate {
        date: date.format("%Y-%m-%d").to_string(),
    })
}

fn month_to_number(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "january" | "jan" => Some(1),
        "february" | "feb" => Some(2),
        "march" | "mar" => Some(3),
        "april" | "apr" => Some(4),
        "may" => Some(5),
        "june" | "jun" => Some(6),
        "july" | "jul" => Some(7),
        "august" | "aug" => Some(8),
        "september" | "sep" | "sept" => Some(9),
        "october" | "oct" => Some(10),
        "november" | "nov" => Some(11),
        "december" | "dec" => Some(12),
        _ => None,
    }
}

fn month_capture_to_period(capture: regex::Captures<'_>) -> Option<TargetPeriod> {
    let month_name = capture.get(1)?.as_str();
    let month = month_to_number(month_name)?;
    if let Some(year) = capture.get(2).and_then(|v| v.as_str().parse::<i32>().ok()) {
        return Some(TargetPeriod::MonthlyYear { year, month });
    }
    Some(TargetPeriod::MonthlyName {
        month: month_name.to_ascii_lowercase(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_temp_market() {
        let market = GammaMarket {
            slug: "highest-temperature-in-nyc-on-february-11-2026-40-41f".to_string(),
            question: "Highest temperature in NYC on February 11? 40-41F".to_string(),
            description:
                "Resolution source for this market will be information from Wunderground for KLGA"
                    .to_string(),
            rules: "whole degrees Fahrenheit".to_string(),
            active: true,
            closed: false,
            archived: false,
            accepting_orders: true,
            tags: vec![],
            outcome_prices: Some(Value::Array(vec![
                Value::String("0.37".to_string()),
                Value::String("0.63".to_string()),
            ])),
            outcomes: Some(Value::Array(vec![
                Value::String("Yes".to_string()),
                Value::String("No".to_string()),
            ])),
            clob_token_ids: Some(Value::Array(vec![
                Value::String("yes-token".to_string()),
                Value::String("no-token".to_string()),
            ])),
        };

        let spec = market.into_contract_spec().expect("expected contract spec");
        assert_eq!(spec.city, "nyc");
        assert_eq!(spec.metric, MetricType::DailyMaxTemperature);
        assert_eq!(spec.settlement_source, "weather_underground");
        assert_eq!(spec.settlement_precision, "whole_degree");
        assert_eq!(spec.bracket.label, "40-41F");
        assert_eq!(spec.bracket.lower_inclusive, Some(40.0));
        assert_eq!(spec.bracket.upper_inclusive, Some(41.0));
        assert_eq!(spec.market_probability, Some(0.37));
        assert_eq!(spec.yes_token_id.as_deref(), Some("yes-token"));
        assert_eq!(spec.no_token_id.as_deref(), Some("no-token"));
        assert_eq!(
            spec.target_period,
            TargetPeriod::DailyDate {
                date: "2026-02-11".to_string()
            }
        );
    }

    #[test]
    fn parses_precip_market() {
        let market = GammaMarket {
            slug: "precipitation-in-nyc-in-march-2-3".to_string(),
            question: "Will NYC have between 2 and 3 inches of precipitation in March?".to_string(),
            description: "The resolution source for this market will be NOAA".to_string(),
            rules: "measures precipitation to 2 decimal places".to_string(),
            active: true,
            closed: false,
            archived: false,
            accepting_orders: true,
            tags: vec![],
            outcome_prices: Some(Value::Array(vec![
                Value::String("0.22".to_string()),
                Value::String("0.78".to_string()),
            ])),
            outcomes: Some(Value::Array(vec![
                Value::String("Yes".to_string()),
                Value::String("No".to_string()),
            ])),
            clob_token_ids: Some(Value::Array(vec![
                Value::String("precip-yes".to_string()),
                Value::String("precip-no".to_string()),
            ])),
        };

        let spec = market.into_contract_spec().expect("expected contract spec");
        assert_eq!(spec.metric, MetricType::MonthlyPrecipitation);
        assert_eq!(spec.settlement_source, "noaa");
        assert_eq!(spec.settlement_precision, "2dp");
        assert_eq!(spec.bracket.lower_inclusive, Some(2.0));
        assert_eq!(spec.bracket.upper_inclusive, Some(3.0));
        assert_eq!(spec.market_probability, Some(0.22));
        assert_eq!(
            spec.target_period,
            TargetPeriod::MonthlyName {
                month: "march".to_string()
            }
        );
    }

    #[test]
    fn parses_slug_compact_threshold_market() {
        let market = GammaMarket {
            slug: "highest-temperature-in-nyc-on-march-8-2026-45forbelow".to_string(),
            question: "Highest temperature in NYC on March 8?".to_string(),
            description: "Wunderground KLGA".to_string(),
            rules: "whole degrees Fahrenheit".to_string(),
            active: true,
            closed: false,
            archived: false,
            accepting_orders: true,
            tags: vec![],
            outcome_prices: Some(Value::String("[\"0.11\", \"0.89\"]".to_string())),
            outcomes: Some(Value::String("[\"Yes\",\"No\"]".to_string())),
            clob_token_ids: Some(Value::String("[\"slug-yes\",\"slug-no\"]".to_string())),
        };

        let spec = market.into_contract_spec().expect("expected contract spec");
        assert_eq!(spec.bracket.lower_inclusive, None);
        assert_eq!(spec.bracket.upper_inclusive, Some(45.0));
        assert_eq!(spec.market_probability, Some(0.11));
        assert_eq!(
            spec.target_period,
            TargetPeriod::DailyDate {
                date: "2026-03-08".to_string()
            }
        );
    }

    #[test]
    fn parses_daily_date_from_question_with_year() {
        let value = infer_target_period(
            "Will the highest temperature in NYC be 40°F on March 9, 2026?",
            "custom-market",
        );
        assert_eq!(
            value,
            TargetPeriod::DailyDate {
                date: "2026-03-09".to_string()
            }
        );
    }

    #[test]
    fn parses_month_when_question_contains_in_city_in_month() {
        let value = infer_target_period(
            "Will NYC have between 2 and 3 inches of precipitation in NYC in March?",
            "precipitation-market",
        );
        assert_eq!(
            value,
            TargetPeriod::MonthlyName {
                month: "march".to_string()
            }
        );
    }

    #[test]
    fn infers_settled_yes_side_when_closed_with_yes_price_one() {
        let market = GammaMarket {
            slug: "m1".to_string(),
            question: "q".to_string(),
            description: "d".to_string(),
            rules: "r".to_string(),
            active: false,
            closed: true,
            archived: false,
            accepting_orders: false,
            tags: vec![],
            outcome_prices: Some(Value::Array(vec![
                Value::String("1.0".to_string()),
                Value::String("0.0".to_string()),
            ])),
            outcomes: Some(Value::Array(vec![
                Value::String("Yes".to_string()),
                Value::String("No".to_string()),
            ])),
            clob_token_ids: None,
        };

        assert_eq!(market.infer_settled_side().as_deref(), Some("yes"));
    }

    #[test]
    fn does_not_infer_settlement_when_market_open() {
        let market = GammaMarket {
            slug: "m2".to_string(),
            question: "q".to_string(),
            description: "d".to_string(),
            rules: "r".to_string(),
            active: true,
            closed: false,
            archived: false,
            accepting_orders: true,
            tags: vec![],
            outcome_prices: Some(Value::Array(vec![
                Value::String("1.0".to_string()),
                Value::String("0.0".to_string()),
            ])),
            outcomes: Some(Value::Array(vec![
                Value::String("Yes".to_string()),
                Value::String("No".to_string()),
            ])),
            clob_token_ids: None,
        };

        assert_eq!(market.infer_settled_side(), None);
    }

    #[test]
    fn infers_settlement_from_numeric_outcome_prices() {
        let market = GammaMarket {
            slug: "m3".to_string(),
            question: "q".to_string(),
            description: "d".to_string(),
            rules: "r".to_string(),
            active: false,
            closed: true,
            archived: false,
            accepting_orders: false,
            tags: vec![],
            outcome_prices: Some(Value::Array(vec![Value::from(0.0), Value::from(1.0)])),
            outcomes: Some(Value::Array(vec![
                Value::String("Yes".to_string()),
                Value::String("No".to_string()),
            ])),
            clob_token_ids: None,
        };

        assert_eq!(market.infer_settled_side().as_deref(), Some("no"));
    }
}
