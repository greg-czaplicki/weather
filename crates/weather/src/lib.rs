use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct WeatherClient {
    client: Client,
    base_url: String,
}

impl WeatherClient {
    pub fn new(base_url: impl Into<String>, user_agent: impl Into<String>) -> Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent.into())
            .timeout(Duration::from_secs(20))
            .build()
            .context("building weather client")?;
        Ok(Self {
            client,
            base_url: base_url.into(),
        })
    }

    pub async fn lookup_point(&self, lat: f64, lon: f64) -> Result<PointProperties> {
        let url = format!("{}/points/{lat},{lon}", self.base_url.trim_end_matches('/'));
        let body = self
            .client
            .get(url)
            .send()
            .await
            .context("requesting points endpoint")?
            .error_for_status()
            .context("weather points non-success status")?
            .json::<PointResponse>()
            .await
            .context("decoding points response")?;
        Ok(body.properties)
    }

    pub async fn fetch_grid_series(&self, grid_data_url: &str) -> Result<ForecastGridSeries> {
        let body = self
            .client
            .get(grid_data_url)
            .send()
            .await
            .context("requesting forecast grid data")?
            .error_for_status()
            .context("forecast grid data non-success status")?
            .json::<GridDataResponse>()
            .await
            .context("decoding forecast grid data")?;

        Ok(ForecastGridSeries {
            max_temperature_unit: body
                .properties
                .max_temperature
                .as_ref()
                .map(|series| series.uom.clone()),
            precipitation_unit: body
                .properties
                .quantitative_precipitation
                .as_ref()
                .map(|series| series.uom.clone()),
            pop_unit: body
                .properties
                .probability_of_precipitation
                .as_ref()
                .map(|series| series.uom.clone()),
            max_temperature_points: collect_values(body.properties.max_temperature.as_ref()),
            precipitation_points: collect_values(
                body.properties.quantitative_precipitation.as_ref(),
            ),
            pop_points: collect_values(body.properties.probability_of_precipitation.as_ref()),
        })
    }

    pub async fn fetch_first_station_id(&self, stations_url: &str) -> Result<Option<String>> {
        let body = self
            .client
            .get(stations_url)
            .send()
            .await
            .context("requesting observation stations")?
            .error_for_status()
            .context("observation stations non-success status")?
            .json::<StationsResponse>()
            .await
            .context("decoding observation stations")?;
        Ok(body
            .features
            .into_iter()
            .next()
            .map(|feature| feature.properties.station_identifier))
    }
}

#[derive(Debug, Clone)]
pub struct ForecastGridSeries {
    pub max_temperature_unit: Option<String>,
    pub precipitation_unit: Option<String>,
    pub pop_unit: Option<String>,
    pub max_temperature_points: Vec<ForecastSeriesPoint>,
    pub precipitation_points: Vec<ForecastSeriesPoint>,
    pub pop_points: Vec<ForecastSeriesPoint>,
}

#[derive(Debug, Clone)]
pub struct ForecastSeriesPoint {
    pub valid_time_start: DateTime<Utc>,
    pub value: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PointResponse {
    pub properties: PointProperties,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PointProperties {
    #[serde(rename = "gridId")]
    pub grid_id: String,
    #[serde(rename = "gridX")]
    pub grid_x: i64,
    #[serde(rename = "gridY")]
    pub grid_y: i64,
    pub forecast: String,
    #[serde(rename = "forecastHourly")]
    pub forecast_hourly: String,
    #[serde(rename = "forecastGridData")]
    pub forecast_grid_data: String,
    #[serde(rename = "observationStations")]
    pub observation_stations: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GridDataResponse {
    properties: GridDataProperties,
}

#[derive(Debug, Clone, Deserialize)]
struct GridDataProperties {
    #[serde(rename = "maxTemperature")]
    max_temperature: Option<TimeSeriesValues>,
    #[serde(rename = "quantitativePrecipitation")]
    quantitative_precipitation: Option<TimeSeriesValues>,
    #[serde(rename = "probabilityOfPrecipitation")]
    probability_of_precipitation: Option<TimeSeriesValues>,
}

#[derive(Debug, Clone, Deserialize)]
struct TimeSeriesValues {
    #[serde(rename = "uom")]
    uom: String,
    values: Vec<TimeSeriesValue>,
}

#[derive(Debug, Clone, Deserialize)]
struct TimeSeriesValue {
    #[serde(rename = "validTime")]
    valid_time: String,
    value: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
struct StationsResponse {
    features: Vec<StationFeature>,
}

#[derive(Debug, Clone, Deserialize)]
struct StationFeature {
    properties: StationProperties,
}

#[derive(Debug, Clone, Deserialize)]
struct StationProperties {
    #[serde(rename = "stationIdentifier")]
    station_identifier: String,
}

fn collect_values(series: Option<&TimeSeriesValues>) -> Vec<ForecastSeriesPoint> {
    series
        .map(|values| {
            values
                .values
                .iter()
                .filter_map(|entry| {
                    let parsed_start = parse_valid_time_start(&entry.valid_time)?;
                    let value = entry.value?;
                    Some(ForecastSeriesPoint {
                        valid_time_start: parsed_start,
                        value,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_valid_time_start(valid_time: &str) -> Option<DateTime<Utc>> {
    let start = valid_time.split('/').next()?;
    let parsed = DateTime::parse_from_rfc3339(start).ok()?;
    Some(parsed.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_time_start() {
        let parsed =
            parse_valid_time_start("2026-03-07T18:00:00+00:00/PT1H").expect("expected parse");
        assert_eq!(parsed.to_rfc3339(), "2026-03-07T18:00:00+00:00");
    }
}
