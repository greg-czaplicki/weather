use chrono::{Datelike, NaiveDate};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use weatherbot_domain::{
    ContractSpec, FairValuePreview, MetricType, Opportunity, StrategyConfig, TargetPeriod,
    WeatherSnapshot,
};

pub fn score_opportunity(
    cfg: &StrategyConfig,
    market_slug: &str,
    fair_probability: Decimal,
    market_probability: Decimal,
) -> Option<Opportunity> {
    if market_probability < cfg.min_price || market_probability > cfg.max_price {
        return None;
    }

    let edge = fair_probability - market_probability;
    let raw_edge_bps = (edge * Decimal::from(10_000i64)).round();
    let adjusted_edge_bps =
        raw_edge_bps.to_i64().unwrap_or_default() - cfg.source_basis_penalty_bps;
    if adjusted_edge_bps < cfg.min_edge_bps {
        return None;
    }

    Some(Opportunity {
        market_slug: market_slug.to_string(),
        fair_probability,
        market_probability,
        adjusted_edge_bps,
        reason: "edge_above_threshold".to_string(),
    })
}

pub fn preview_fair_value(
    cfg: &StrategyConfig,
    contract: &ContractSpec,
    weather: &WeatherSnapshot,
) -> Option<FairValuePreview> {
    let signal_value = infer_signal_value(contract, weather)?;
    let fair_yes_probability = estimate_bracket_probability(contract, signal_value);
    let fair_no_probability = (1.0 - fair_yes_probability).clamp(0.01, 0.99);
    let market_yes_probability = contract.market_probability.unwrap_or(0.50);
    let market_no_probability = (1.0 - market_yes_probability).clamp(0.01, 0.99);

    let edge_yes_bps = ((fair_yes_probability - market_yes_probability) * 10_000.0).round() as i64
        - cfg.source_basis_penalty_bps;
    let edge_no_bps = ((fair_no_probability - market_no_probability) * 10_000.0).round() as i64
        - cfg.source_basis_penalty_bps;

    let (recommended_side, fair_probability, market_probability, edge_bps) =
        if edge_no_bps > edge_yes_bps {
            (
                "no".to_string(),
                fair_no_probability,
                market_no_probability,
                edge_no_bps,
            )
        } else {
            (
                "yes".to_string(),
                fair_yes_probability,
                market_yes_probability,
                edge_yes_bps,
            )
        };

    let fair_decimal = Decimal::from_f64_retain(fair_probability)?;
    let market_decimal = Decimal::from_f64_retain(market_probability)?;
    let edge = fair_decimal - market_decimal;
    let raw_edge_bps = (edge * Decimal::from(10_000i64)).round();
    let _derived_edge_bps =
        raw_edge_bps.to_i64().unwrap_or_default() - cfg.source_basis_penalty_bps;

    Some(FairValuePreview {
        observed_at: weather.fetched_at,
        market_slug: contract.market_slug.clone(),
        city: contract.city.clone(),
        metric: contract.metric.clone(),
        target_period: contract.target_period.clone(),
        recommended_side,
        signal_value,
        signal_unit: expected_unit(&contract.metric).to_string(),
        fair_probability,
        market_probability,
        edge_bps,
        yes_token_id: contract.yes_token_id.clone(),
        no_token_id: contract.no_token_id.clone(),
    })
}

fn infer_signal_value(contract: &ContractSpec, weather: &WeatherSnapshot) -> Option<f64> {
    let filtered = filter_points_by_period(&contract.target_period, &contract.metric, weather);
    match contract.metric {
        MetricType::DailyMaxTemperature => {
            let max_c = filtered
                .temperature
                .iter()
                .copied()
                .max_by(|a, b| a.total_cmp(b))?;
            Some(to_fahrenheit(
                max_c,
                weather.max_temperature_unit.as_deref(),
            ))
        }
        MetricType::MonthlyPrecipitation => {
            if filtered.precipitation.is_empty() {
                return None;
            }
            let sum_mm = filtered.precipitation.iter().copied().sum::<f64>();
            Some(to_inches(sum_mm, weather.precipitation_unit.as_deref()))
        }
    }
}

#[derive(Default)]
struct FilteredSeries {
    temperature: Vec<f64>,
    precipitation: Vec<f64>,
}

fn filter_points_by_period(
    target_period: &TargetPeriod,
    metric: &MetricType,
    weather: &WeatherSnapshot,
) -> FilteredSeries {
    let mut out = FilteredSeries::default();

    match target_period {
        TargetPeriod::DailyDate { date } => {
            let Ok(parsed) = NaiveDate::parse_from_str(date, "%Y-%m-%d") else {
                return out;
            };
            out.temperature = weather
                .max_temperature_points
                .iter()
                .filter(|row| row.valid_time_start.date_naive() == parsed)
                .map(|row| row.value)
                .collect();
            out.precipitation = weather
                .precipitation_points
                .iter()
                .filter(|row| row.valid_time_start.date_naive() == parsed)
                .map(|row| row.value)
                .collect();
        }
        TargetPeriod::MonthlyYear { year, month } => {
            out.temperature = weather
                .max_temperature_points
                .iter()
                .filter(|row| {
                    row.valid_time_start.year() == *year && row.valid_time_start.month() == *month
                })
                .map(|row| row.value)
                .collect();
            out.precipitation = weather
                .precipitation_points
                .iter()
                .filter(|row| {
                    row.valid_time_start.year() == *year && row.valid_time_start.month() == *month
                })
                .map(|row| row.value)
                .collect();
        }
        TargetPeriod::MonthlyName { month } => {
            let Some(parsed_month) = parse_month_name(month) else {
                return out;
            };
            out.temperature = weather
                .max_temperature_points
                .iter()
                .filter(|row| row.valid_time_start.month() == parsed_month)
                .map(|row| row.value)
                .collect();
            out.precipitation = weather
                .precipitation_points
                .iter()
                .filter(|row| row.valid_time_start.month() == parsed_month)
                .map(|row| row.value)
                .collect();
        }
        TargetPeriod::Unspecified => {
            out.temperature = weather
                .max_temperature_points
                .iter()
                .map(|row| row.value)
                .collect();
            out.precipitation = weather
                .precipitation_points
                .iter()
                .map(|row| row.value)
                .collect();
        }
    }

    let _ = metric;

    out
}

fn parse_month_name(name: &str) -> Option<u32> {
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

fn estimate_bracket_probability(contract: &ContractSpec, signal_value: f64) -> f64 {
    let lower = contract.bracket.lower_inclusive;
    let upper = contract.bracket.upper_inclusive;
    match (lower, upper) {
        (Some(lo), Some(hi)) => {
            let width = (hi - lo).abs().max(0.5);
            let midpoint = (lo + hi) / 2.0;
            let distance = (signal_value - midpoint).abs();
            (1.0 - (distance / (width * 3.0))).clamp(0.01, 0.99)
        }
        (Some(lo), None) => {
            if signal_value >= lo {
                0.75
            } else {
                0.25
            }
        }
        (None, Some(hi)) => {
            if signal_value <= hi {
                0.75
            } else {
                0.25
            }
        }
        (None, None) => 0.50,
    }
}

fn expected_unit(metric: &MetricType) -> &'static str {
    match metric {
        MetricType::DailyMaxTemperature => "f",
        MetricType::MonthlyPrecipitation => "inch",
    }
}

fn to_fahrenheit(value: f64, unit: Option<&str>) -> f64 {
    let normalized = unit.unwrap_or_default().to_ascii_lowercase();
    if normalized.contains("degc") || normalized.contains("celsius") {
        (value * 9.0 / 5.0) + 32.0
    } else {
        value
    }
}

fn to_inches(value: f64, unit: Option<&str>) -> f64 {
    let normalized = unit.unwrap_or_default().to_ascii_lowercase();
    if normalized.contains("mm") {
        value / 25.4
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use weatherbot_domain::{Bracket, TargetPeriod, WeatherSeriesPoint};

    #[test]
    fn converts_celsius_to_fahrenheit() {
        let result = to_fahrenheit(10.0, Some("wmoUnit:degC"));
        assert!((result - 50.0).abs() < 0.0001);
    }

    #[test]
    fn builds_preview_from_temp_snapshot() {
        let contract = ContractSpec {
            market_slug: "test".to_string(),
            question: "Highest temp".to_string(),
            city: "nyc".to_string(),
            metric: MetricType::DailyMaxTemperature,
            target_period: TargetPeriod::DailyDate {
                date: "2026-03-08".to_string(),
            },
            bracket: Bracket {
                label: "60-62F".to_string(),
                lower_inclusive: Some(60.0),
                upper_inclusive: Some(62.0),
                unit: "f".to_string(),
            },
            settlement_source: "weather_underground".to_string(),
            settlement_precision: "whole_degree".to_string(),
            market_probability: Some(0.30),
            yes_token_id: Some("yes-token".to_string()),
            no_token_id: Some("no-token".to_string()),
        };
        let weather = WeatherSnapshot {
            fetched_at: Utc::now(),
            city_key: "nyc".to_string(),
            grid_id: "OKX".to_string(),
            grid_x: 1,
            grid_y: 2,
            first_station_id: Some("KNYC".to_string()),
            max_temperature_unit: Some("wmoUnit:degC".to_string()),
            precipitation_unit: Some("wmoUnit:mm".to_string()),
            pop_unit: Some("wmoUnit:percent".to_string()),
            max_temperature_points: vec![WeatherSeriesPoint {
                valid_time_start: chrono::DateTime::parse_from_rfc3339("2026-03-08T12:00:00+00:00")
                    .expect("valid ts")
                    .with_timezone(&Utc),
                value: 16.0,
            }],
            precipitation_points: vec![],
            pop_points: vec![],
        };
        let cfg = StrategyConfig {
            min_edge_bps: 50,
            min_price: Decimal::new(1, 2),
            max_price: Decimal::new(99, 2),
            source_basis_penalty_bps: 100,
            max_open_positions: 10,
        };

        let preview = preview_fair_value(&cfg, &contract, &weather).expect("preview");
        assert_eq!(preview.market_slug, "test");
        assert!(preview.fair_probability > 0.30);
    }

    #[test]
    fn filters_monthly_precip_by_month() {
        let contract = ContractSpec {
            market_slug: "precip".to_string(),
            question: "precip".to_string(),
            city: "nyc".to_string(),
            metric: MetricType::MonthlyPrecipitation,
            target_period: TargetPeriod::MonthlyYear {
                year: 2026,
                month: 3,
            },
            bracket: Bracket {
                label: "2-3".to_string(),
                lower_inclusive: Some(2.0),
                upper_inclusive: Some(3.0),
                unit: "inch".to_string(),
            },
            settlement_source: "noaa".to_string(),
            settlement_precision: "2dp".to_string(),
            market_probability: Some(0.4),
            yes_token_id: Some("precip-yes".to_string()),
            no_token_id: Some("precip-no".to_string()),
        };
        let weather = WeatherSnapshot {
            fetched_at: Utc::now(),
            city_key: "nyc".to_string(),
            grid_id: "OKX".to_string(),
            grid_x: 1,
            grid_y: 2,
            first_station_id: None,
            max_temperature_unit: Some("wmoUnit:degC".to_string()),
            precipitation_unit: Some("wmoUnit:mm".to_string()),
            pop_unit: Some("wmoUnit:percent".to_string()),
            max_temperature_points: vec![],
            precipitation_points: vec![
                WeatherSeriesPoint {
                    valid_time_start: chrono::DateTime::parse_from_rfc3339(
                        "2026-03-02T00:00:00+00:00",
                    )
                    .expect("valid ts")
                    .with_timezone(&Utc),
                    value: 25.4,
                },
                WeatherSeriesPoint {
                    valid_time_start: chrono::DateTime::parse_from_rfc3339(
                        "2026-04-02T00:00:00+00:00",
                    )
                    .expect("valid ts")
                    .with_timezone(&Utc),
                    value: 50.8,
                },
            ],
            pop_points: vec![],
        };
        let cfg = StrategyConfig {
            min_edge_bps: 50,
            min_price: Decimal::new(1, 2),
            max_price: Decimal::new(99, 2),
            source_basis_penalty_bps: 100,
            max_open_positions: 10,
        };

        let preview = preview_fair_value(&cfg, &contract, &weather).expect("preview");
        assert!((preview.signal_value - 1.0).abs() < 0.0001);
    }

    #[test]
    fn returns_none_when_target_period_missing_from_snapshot() {
        let contract = ContractSpec {
            market_slug: "missing".to_string(),
            question: "missing".to_string(),
            city: "nyc".to_string(),
            metric: MetricType::DailyMaxTemperature,
            target_period: TargetPeriod::DailyDate {
                date: "2099-01-01".to_string(),
            },
            bracket: Bracket {
                label: "50-51".to_string(),
                lower_inclusive: Some(50.0),
                upper_inclusive: Some(51.0),
                unit: "f".to_string(),
            },
            settlement_source: "weather_underground".to_string(),
            settlement_precision: "whole_degree".to_string(),
            market_probability: Some(0.5),
            yes_token_id: Some("yes-token".to_string()),
            no_token_id: Some("no-token".to_string()),
        };
        let weather = WeatherSnapshot {
            fetched_at: Utc::now(),
            city_key: "nyc".to_string(),
            grid_id: "OKX".to_string(),
            grid_x: 1,
            grid_y: 2,
            first_station_id: None,
            max_temperature_unit: Some("wmoUnit:degC".to_string()),
            precipitation_unit: Some("wmoUnit:mm".to_string()),
            pop_unit: Some("wmoUnit:percent".to_string()),
            max_temperature_points: vec![WeatherSeriesPoint {
                valid_time_start: chrono::DateTime::parse_from_rfc3339("2026-03-08T12:00:00+00:00")
                    .expect("valid ts")
                    .with_timezone(&Utc),
                value: 16.0,
            }],
            precipitation_points: vec![],
            pop_points: vec![],
        };
        let cfg = StrategyConfig {
            min_edge_bps: 50,
            min_price: Decimal::new(1, 2),
            max_price: Decimal::new(99, 2),
            source_basis_penalty_bps: 100,
            max_open_positions: 10,
        };

        let preview = preview_fair_value(&cfg, &contract, &weather);
        assert!(preview.is_none());
    }
}
