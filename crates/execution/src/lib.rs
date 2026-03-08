use chrono::{DateTime, Datelike, NaiveDate, Utc};
use rust_decimal::Decimal;
use weatherbot_domain::{
    FairValuePreview, LiveConfig, LiveIntent, LiveIntentRejection, LiveIntentSummary, RiskConfig,
    TargetPeriod,
};

#[derive(Debug, Clone)]
pub struct TradeIntent {
    pub market_slug: String,
    pub side: String,
    pub price: Decimal,
    pub notional_usd: Decimal,
}

pub fn within_risk_limits(
    cfg: &RiskConfig,
    intent: &TradeIntent,
    current_exposure: Decimal,
) -> bool {
    intent.notional_usd <= cfg.max_notional_per_trade_usd
        && current_exposure + intent.notional_usd <= cfg.max_total_exposure_usd
}

pub fn prepare_live_intents(
    previews: &[FairValuePreview],
    risk: &RiskConfig,
    live: &LiveConfig,
    now: DateTime<Utc>,
) -> (Vec<LiveIntent>, Vec<LiveIntentRejection>, LiveIntentSummary) {
    let mut sorted = previews.to_vec();
    sorted.sort_by(|a, b| b.edge_bps.cmp(&a.edge_bps));

    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    let mut exposure = Decimal::ZERO;

    if !live.enabled {
        let rejections = sorted
            .into_iter()
            .map(|preview| LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "live_disabled".to_string(),
            })
            .collect::<Vec<_>>();
        let summary = LiveIntentSummary {
            generated_at: now,
            accepted: 0,
            rejected: rejections.len(),
            exposure_usd: Decimal::ZERO,
            emergency_stop: live.emergency_stop,
        };
        return (accepted, rejections, summary);
    }

    if live.emergency_stop {
        let rejections = sorted
            .into_iter()
            .map(|preview| LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "emergency_stop".to_string(),
            })
            .collect::<Vec<_>>();
        let summary = LiveIntentSummary {
            generated_at: now,
            accepted: 0,
            rejected: rejections.len(),
            exposure_usd: Decimal::ZERO,
            emergency_stop: true,
        };
        return (accepted, rejections, summary);
    }

    let price_floor = Decimal::new(1, 2);
    let price_cap = Decimal::new(99, 2);
    let notional = live
        .notional_per_order_usd
        .min(risk.max_notional_per_trade_usd);

    for preview in sorted {
        if accepted.len() >= live.max_orders_per_run {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "max_orders_reached".to_string(),
            });
            continue;
        }
        if preview.edge_bps < live.min_live_edge_bps {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "edge_below_live_threshold".to_string(),
            });
            continue;
        }

        let age_sec = (now - preview.observed_at).num_seconds();
        if age_sec > live.max_signal_age_sec {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "stale_signal".to_string(),
            });
            continue;
        }

        if let Some(reason) = resolution_window_rejection(&preview.target_period, now, live) {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: reason.to_string(),
            });
            continue;
        }

        let side = preview.recommended_side.as_str();
        let selected_token_id = if side == "yes" {
            preview.yes_token_id.clone()
        } else {
            preview.no_token_id.clone()
        };
        let Some(token_id) = selected_token_id.filter(|token| !token.trim().is_empty()) else {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "missing_token_id".to_string(),
            });
            continue;
        };
        let Some(mut price) = Decimal::from_f64_retain(preview.market_probability) else {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "invalid_market_probability".to_string(),
            });
            continue;
        };
        if price < price_floor {
            price = price_floor;
        }
        if price > price_cap {
            price = price_cap;
        }

        let intent = TradeIntent {
            market_slug: preview.market_slug.clone(),
            side: side.to_string(),
            price,
            notional_usd: notional,
        };
        if !within_risk_limits(risk, &intent, exposure) {
            rejected.push(LiveIntentRejection {
                observed_at: preview.observed_at,
                market_slug: preview.market_slug,
                city: preview.city,
                reason: "risk_limit_exceeded".to_string(),
            });
            continue;
        }

        exposure += intent.notional_usd;
        accepted.push(LiveIntent {
            observed_at: preview.observed_at,
            market_slug: intent.market_slug,
            city: preview.city,
            target_period: preview.target_period,
            side: intent.side,
            token_id,
            price: intent.price,
            notional_usd: intent.notional_usd,
            net_edge_bps: preview.edge_bps,
        });
    }

    let summary = LiveIntentSummary {
        generated_at: now,
        accepted: accepted.len(),
        rejected: rejected.len(),
        exposure_usd: exposure,
        emergency_stop: false,
    };
    (accepted, rejected, summary)
}

pub fn intent_allowed(intent: &LiveIntent, live: &LiveConfig) -> bool {
    let city_allowed = live.allowed_cities.is_empty()
        || live
            .allowed_cities
            .iter()
            .any(|city| city.eq_ignore_ascii_case(&intent.city));
    let market_allowed = live.allowed_market_prefixes.is_empty()
        || live
            .allowed_market_prefixes
            .iter()
            .any(|prefix| intent.market_slug.starts_with(prefix));
    city_allowed && market_allowed
}

pub fn idempotency_key(intent: &LiveIntent) -> String {
    let stamp = intent.observed_at.format("%Y%m%dT%H%M%SZ");
    let normalized_market = intent
        .market_slug
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();
    format!(
        "wb-{}-{}-{}-{}",
        stamp, normalized_market, intent.side, intent.notional_usd
    )
}

pub fn resolution_window_rejection(
    target_period: &TargetPeriod,
    now: DateTime<Utc>,
    live: &LiveConfig,
) -> Option<&'static str> {
    let Some(resolution_at) = estimate_resolution_utc(target_period, now) else {
        if live.block_on_unknown_resolution {
            return Some("unknown_resolution_window");
        }
        return None;
    };
    let seconds_to_resolution = (resolution_at - now).num_seconds();
    let threshold = match target_period {
        TargetPeriod::DailyDate { .. } => live.min_seconds_to_resolution_daily,
        TargetPeriod::MonthlyYear { .. } | TargetPeriod::MonthlyName { .. } => {
            live.min_seconds_to_resolution_monthly
        }
        TargetPeriod::Unspecified => 0,
    };
    if seconds_to_resolution <= threshold {
        return Some("near_resolution_window");
    }
    None
}

fn estimate_resolution_utc(
    target_period: &TargetPeriod,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    match target_period {
        TargetPeriod::DailyDate { date } => {
            let parsed = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
            let next_day = parsed.succ_opt()?;
            Some(DateTime::from_naive_utc_and_offset(
                next_day.and_hms_opt(0, 0, 0)?,
                Utc,
            ))
        }
        TargetPeriod::MonthlyYear { year, month } => {
            let (next_year, next_month) = if *month == 12 {
                (*year + 1, 1)
            } else {
                (*year, *month + 1)
            };
            let boundary = NaiveDate::from_ymd_opt(next_year, next_month, 1)?;
            Some(DateTime::from_naive_utc_and_offset(
                boundary.and_hms_opt(0, 0, 0)?,
                Utc,
            ))
        }
        TargetPeriod::MonthlyName { month } => {
            let month_num = parse_month_name(month)?;
            let mut year = now.year();
            if month_num < now.month() {
                year += 1;
            }
            let (next_year, next_month) = if month_num == 12 {
                (year + 1, 1)
            } else {
                (year, month_num + 1)
            };
            let boundary = NaiveDate::from_ymd_opt(next_year, next_month, 1)?;
            Some(DateTime::from_naive_utc_and_offset(
                boundary.and_hms_opt(0, 0, 0)?,
                Utc,
            ))
        }
        TargetPeriod::Unspecified => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use weatherbot_domain::{MetricType, RiskConfig, TargetPeriod};

    #[test]
    fn blocks_when_emergency_stop_enabled() {
        let previews = vec![FairValuePreview {
            observed_at: Utc::now(),
            market_slug: "m1".to_string(),
            city: "nyc".to_string(),
            metric: MetricType::DailyMaxTemperature,
            target_period: TargetPeriod::Unspecified,
            recommended_side: "yes".to_string(),
            signal_value: 50.0,
            signal_unit: "f".to_string(),
            fair_probability: 0.7,
            market_probability: 0.4,
            edge_bps: 3000,
            yes_token_id: Some("m1-yes".to_string()),
            no_token_id: Some("m1-no".to_string()),
        }];
        let risk = RiskConfig {
            max_notional_per_trade_usd: Decimal::new(3, 0),
            max_daily_loss_usd: Decimal::new(25, 0),
            max_total_exposure_usd: Decimal::new(100, 0),
        };
        let live = LiveConfig {
            enabled: true,
            emergency_stop: true,
            dry_run: true,
            max_signal_age_sec: 600,
            min_live_edge_bps: 200,
            max_orders_per_run: 5,
            notional_per_order_usd: Decimal::new(1, 0),
            min_seconds_to_resolution_daily: 0,
            min_seconds_to_resolution_monthly: 0,
            block_on_unknown_resolution: false,
            allowed_cities: vec!["nyc".to_string()],
            allowed_market_prefixes: vec!["m".to_string()],
        };

        let (accepted, rejected, summary) =
            prepare_live_intents(&previews, &risk, &live, Utc::now());
        assert!(accepted.is_empty());
        assert_eq!(rejected.len(), 1);
        assert!(summary.emergency_stop);
    }

    #[test]
    fn applies_allowlists() {
        let live = LiveConfig {
            enabled: true,
            emergency_stop: false,
            dry_run: true,
            max_signal_age_sec: 600,
            min_live_edge_bps: 200,
            max_orders_per_run: 5,
            notional_per_order_usd: Decimal::new(1, 0),
            min_seconds_to_resolution_daily: 0,
            min_seconds_to_resolution_monthly: 0,
            block_on_unknown_resolution: false,
            allowed_cities: vec!["nyc".to_string()],
            allowed_market_prefixes: vec!["highest-temperature".to_string()],
        };
        let intent_ok = LiveIntent {
            observed_at: Utc::now(),
            market_slug: "highest-temperature-in-nyc-on-march-8".to_string(),
            city: "nyc".to_string(),
            target_period: TargetPeriod::Unspecified,
            side: "yes".to_string(),
            token_id: "token-yes".to_string(),
            price: Decimal::new(40, 2),
            notional_usd: Decimal::new(1, 0),
            net_edge_bps: 400,
        };
        let intent_bad_city = LiveIntent {
            city: "seattle".to_string(),
            ..intent_ok.clone()
        };
        assert!(intent_allowed(&intent_ok, &live));
        assert!(!intent_allowed(&intent_bad_city, &live));
    }

    #[test]
    fn builds_stable_idempotency_key() {
        let intent = LiveIntent {
            observed_at: chrono::DateTime::parse_from_rfc3339("2026-03-07T23:00:00+00:00")
                .expect("valid ts")
                .with_timezone(&Utc),
            market_slug: "highest-temperature-in-nyc-on-march-8-2026-50-51f".to_string(),
            city: "nyc".to_string(),
            target_period: TargetPeriod::Unspecified,
            side: "yes".to_string(),
            token_id: "token-yes".to_string(),
            price: Decimal::new(45, 2),
            notional_usd: Decimal::new(1, 0),
            net_edge_bps: 550,
        };
        let key = idempotency_key(&intent);
        assert_eq!(
            key,
            "wb-20260307T230000Z-highest-temperature-in-nyc-on-march-8-2026-50-51f-yes-1"
        );
    }

    #[test]
    fn enforces_max_orders_and_stale_signal() {
        let now = Utc::now();
        let previews = vec![
            FairValuePreview {
                observed_at: now,
                market_slug: "m1".to_string(),
                city: "nyc".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 50.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.7,
                market_probability: 0.4,
                edge_bps: 3000,
                yes_token_id: Some("m1-yes".to_string()),
                no_token_id: Some("m1-no".to_string()),
            },
            FairValuePreview {
                observed_at: now - chrono::Duration::seconds(10_000),
                market_slug: "m2".to_string(),
                city: "nyc".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 51.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.7,
                market_probability: 0.4,
                edge_bps: 2900,
                yes_token_id: Some("m2-yes".to_string()),
                no_token_id: Some("m2-no".to_string()),
            },
            FairValuePreview {
                observed_at: now,
                market_slug: "m3".to_string(),
                city: "nyc".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 52.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.7,
                market_probability: 0.4,
                edge_bps: 2800,
                yes_token_id: Some("m3-yes".to_string()),
                no_token_id: Some("m3-no".to_string()),
            },
        ];

        let risk = RiskConfig {
            max_notional_per_trade_usd: Decimal::new(1, 0),
            max_daily_loss_usd: Decimal::new(25, 0),
            max_total_exposure_usd: Decimal::new(2, 0),
        };
        let live = LiveConfig {
            enabled: true,
            emergency_stop: false,
            dry_run: true,
            max_signal_age_sec: 900,
            min_live_edge_bps: 200,
            max_orders_per_run: 2,
            notional_per_order_usd: Decimal::new(1, 0),
            min_seconds_to_resolution_daily: 0,
            min_seconds_to_resolution_monthly: 0,
            block_on_unknown_resolution: false,
            allowed_cities: vec![],
            allowed_market_prefixes: vec![],
        };

        let (accepted, rejected, _) = prepare_live_intents(&previews, &risk, &live, now);
        assert_eq!(accepted.len(), 2);
        assert!(rejected.iter().any(|r| r.reason == "stale_signal"));
    }

    #[test]
    fn clamps_price_and_respects_risk_exposure() {
        let now = Utc::now();
        let previews = vec![
            FairValuePreview {
                observed_at: now,
                market_slug: "m1".to_string(),
                city: "nyc".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 50.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.9,
                market_probability: 0.001,
                edge_bps: 8000,
                yes_token_id: Some("m1-yes".to_string()),
                no_token_id: Some("m1-no".to_string()),
            },
            FairValuePreview {
                observed_at: now,
                market_slug: "m2".to_string(),
                city: "nyc".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 50.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.9,
                market_probability: 0.999,
                edge_bps: 7000,
                yes_token_id: Some("m2-yes".to_string()),
                no_token_id: Some("m2-no".to_string()),
            },
        ];
        let risk = RiskConfig {
            max_notional_per_trade_usd: Decimal::new(1, 0),
            max_daily_loss_usd: Decimal::new(25, 0),
            max_total_exposure_usd: Decimal::new(1, 0),
        };
        let live = LiveConfig {
            enabled: true,
            emergency_stop: false,
            dry_run: true,
            max_signal_age_sec: 900,
            min_live_edge_bps: 200,
            max_orders_per_run: 5,
            notional_per_order_usd: Decimal::new(1, 0),
            min_seconds_to_resolution_daily: 0,
            min_seconds_to_resolution_monthly: 0,
            block_on_unknown_resolution: false,
            allowed_cities: vec![],
            allowed_market_prefixes: vec![],
        };

        let (accepted, rejected, _) = prepare_live_intents(&previews, &risk, &live, now);
        assert_eq!(accepted.len(), 1);
        assert!(accepted[0].price >= Decimal::new(1, 2));
        assert!(accepted[0].price <= Decimal::new(99, 2));
        assert!(rejected.iter().any(|r| r.reason == "risk_limit_exceeded"));
    }

    #[test]
    fn blocks_daily_market_near_resolution_cutoff() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-03-08T20:00:00+00:00")
            .expect("valid ts")
            .with_timezone(&Utc);
        let previews = vec![FairValuePreview {
            observed_at: now,
            market_slug: "m1".to_string(),
            city: "nyc".to_string(),
            metric: MetricType::DailyMaxTemperature,
            target_period: TargetPeriod::DailyDate {
                date: "2026-03-08".to_string(),
            },
            recommended_side: "yes".to_string(),
            signal_value: 50.0,
            signal_unit: "f".to_string(),
            fair_probability: 0.8,
            market_probability: 0.2,
            edge_bps: 5000,
            yes_token_id: Some("m1-yes".to_string()),
            no_token_id: Some("m1-no".to_string()),
        }];
        let risk = RiskConfig {
            max_notional_per_trade_usd: Decimal::new(1, 0),
            max_daily_loss_usd: Decimal::new(25, 0),
            max_total_exposure_usd: Decimal::new(2, 0),
        };
        let live = LiveConfig {
            enabled: true,
            emergency_stop: false,
            dry_run: true,
            max_signal_age_sec: 900,
            min_live_edge_bps: 200,
            max_orders_per_run: 2,
            notional_per_order_usd: Decimal::new(1, 0),
            min_seconds_to_resolution_daily: 6 * 3600,
            min_seconds_to_resolution_monthly: 24 * 3600,
            block_on_unknown_resolution: true,
            allowed_cities: vec![],
            allowed_market_prefixes: vec![],
        };

        let (accepted, rejected, _) = prepare_live_intents(&previews, &risk, &live, now);
        assert!(accepted.is_empty());
        assert!(rejected
            .iter()
            .any(|r| r.reason == "near_resolution_window"));
    }
}
