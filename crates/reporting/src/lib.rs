use chrono::Utc;
use std::collections::HashMap;
use weatherbot_domain::{
    CityPaperSummary, FairValuePreview, PaperSimulationSummary, PaperTradeEvent,
};

#[derive(Debug, Clone)]
pub struct PaperSimConfig {
    pub max_trades: usize,
    pub stake_usd: f64,
    pub max_total_exposure_usd: f64,
    pub fee_bps: i64,
    pub slippage_bps: i64,
}

pub fn build_paper_simulation(
    previews: &[FairValuePreview],
    config: &PaperSimConfig,
) -> (Vec<PaperTradeEvent>, PaperSimulationSummary) {
    let mut sorted = previews.to_vec();
    sorted.sort_by(|a, b| b.edge_bps.cmp(&a.edge_bps));

    let mut trades = Vec::new();
    let mut exposure = 0.0f64;
    let mut exposure_capped = false;

    for preview in sorted {
        if preview.edge_bps <= 0 {
            continue;
        }
        if trades.len() >= config.max_trades {
            break;
        }
        if exposure + config.stake_usd > config.max_total_exposure_usd {
            exposure_capped = true;
            break;
        }

        let side = if preview.fair_probability >= preview.market_probability {
            "yes"
        } else {
            "no"
        };
        let net_edge_bps = preview.edge_bps - config.fee_bps - config.slippage_bps;
        let expected_edge_capture_usd = config.stake_usd * (net_edge_bps as f64 / 10_000.0);

        trades.push(PaperTradeEvent {
            observed_at: preview.observed_at,
            market_slug: preview.market_slug,
            city: preview.city,
            side: side.to_string(),
            stake_usd: config.stake_usd,
            fair_probability: preview.fair_probability,
            market_probability: preview.market_probability,
            net_edge_bps,
            expected_edge_capture_usd,
        });
        exposure += config.stake_usd;
    }

    let total_expected_edge_capture_usd = trades
        .iter()
        .map(|trade| trade.expected_edge_capture_usd)
        .sum::<f64>();
    let average_net_edge_bps = if trades.is_empty() {
        0.0
    } else {
        trades
            .iter()
            .map(|trade| trade.net_edge_bps as f64)
            .sum::<f64>()
            / trades.len() as f64
    };

    let mut by_city_map: HashMap<String, (usize, f64)> = HashMap::new();
    for trade in &trades {
        let entry = by_city_map.entry(trade.city.clone()).or_insert((0, 0.0));
        entry.0 += 1;
        entry.1 += trade.expected_edge_capture_usd;
    }
    let mut by_city = by_city_map
        .into_iter()
        .map(
            |(city, (count, expected_edge_capture_usd))| CityPaperSummary {
                city,
                trades: count,
                expected_edge_capture_usd,
            },
        )
        .collect::<Vec<_>>();
    by_city.sort_by(|a, b| {
        b.expected_edge_capture_usd
            .total_cmp(&a.expected_edge_capture_usd)
    });

    let summary = PaperSimulationSummary {
        generated_at: Utc::now(),
        trades: trades.len(),
        total_stake_usd: exposure,
        total_expected_edge_capture_usd,
        average_net_edge_bps,
        settlement_evaluated: false,
        max_total_exposure_usd: config.max_total_exposure_usd,
        exposure_capped,
        by_city,
    };

    (trades, summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use weatherbot_domain::{FairValuePreview, MetricType, TargetPeriod};

    #[test]
    fn builds_sorted_paper_trades() {
        let previews = vec![
            FairValuePreview {
                observed_at: Utc::now(),
                market_slug: "a".to_string(),
                city: "nyc".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 50.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.60,
                market_probability: 0.30,
                edge_bps: 3000,
                yes_token_id: Some("yes-a".to_string()),
                no_token_id: Some("no-a".to_string()),
            },
            FairValuePreview {
                observed_at: Utc::now(),
                market_slug: "b".to_string(),
                city: "seattle".to_string(),
                metric: MetricType::DailyMaxTemperature,
                target_period: TargetPeriod::Unspecified,
                recommended_side: "yes".to_string(),
                signal_value: 45.0,
                signal_unit: "f".to_string(),
                fair_probability: 0.55,
                market_probability: 0.35,
                edge_bps: 2000,
                yes_token_id: Some("yes-b".to_string()),
                no_token_id: Some("no-b".to_string()),
            },
        ];
        let cfg = PaperSimConfig {
            max_trades: 10,
            stake_usd: 3.0,
            max_total_exposure_usd: 100.0,
            fee_bps: 50,
            slippage_bps: 50,
        };

        let (trades, summary) = build_paper_simulation(&previews, &cfg);
        assert_eq!(trades.len(), 2);
        assert!(summary.total_expected_edge_capture_usd > 0.0);
        assert_eq!(trades[0].market_slug, "a");
        assert!(!summary.settlement_evaluated);
    }
}
