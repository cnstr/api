use super::{
	cached, facts_where, internal, parse_limit, require_clickhouse, top_groups, Dimension,
	Filter, Range, Window,
};
use crate::helpers::{clickhouse_array, clickhouse_rows};
use axum::{extract::Query, response::Response};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Deserialize)]
pub struct TimeseriesParams {
	by: Option<String>,
	range: Option<String>,
	limit: Option<u8>,
	repository: Option<String>,
	package: Option<String>,
}

#[derive(Deserialize)]
struct BucketRow {
	bucket: i64,
	#[serde(default)]
	key: String,
	value: u64,
}

/// Downloads over time, optionally split into one series per group, for
/// line and stacked area panels. Points are [unix seconds, downloads] and
/// every bucket in the range is present, zero when nothing happened.
pub async fn timeseries(Query(params): Query<TimeseriesParams>) -> Response {
	if let Err(response) = require_clickhouse() {
		return response;
	}

	let dimension = match params.by.as_deref().map(Dimension::parse).transpose() {
		Ok(dimension) => dimension,
		Err(response) => return response,
	};

	let range = match Range::parse(params.range.as_deref()) {
		Ok(range) => range,
		Err(response) => return response,
	};

	let limit = match parse_limit(params.limit, 5, 10) {
		Ok(limit) => limit,
		Err(response) => return response,
	};

	let filter = match Filter::parse(params.repository.as_deref(), params.package.as_deref()).await
	{
		Ok(filter) => filter,
		Err(response) => return response,
	};

	let key = format!(
		"timeseries?by={}&range={}&limit={}&{}",
		dimension.map_or("", |dimension| dimension.name()),
		range.name(),
		limit,
		filter.cache_key()
	);

	cached(key, || async move {
		let window = Window::new(range);
		let (clause, mut query_params) = facts_where(&window, &filter);
		query_params.push(("step", window.step.to_string()));

		let totals_sql = format!(
			"
			SELECT
				intDiv(toUInt32(hour), {{step:UInt32}}) * {{step:UInt32}} AS bucket,
				sum(downloads) AS value
			FROM download_facts_hourly
			WHERE {clause}
			GROUP BY bucket
			"
		);

		let totals: HashMap<i64, u64> = clickhouse_rows::<BucketRow>(&totals_sql, &query_params)
			.await
			.map_err(internal)?
			.into_iter()
			.map(|row| (row.bucket, row.value))
			.collect();

		let mut series = Vec::new();

		let Some(dimension) = dimension else {
			series.push(series_json("downloads", "Downloads", &window, &totals));
			return Ok(response_json(None, range, &window, series));
		};

		let (groups, _) = top_groups(dimension, &window, &filter, limit)
			.await
			.map_err(internal)?;

		// Several rollup values can make up one group, e.g. "" and "unknown"
		let mut owner: HashMap<&str, usize> = HashMap::new();
		let mut raw_keys = Vec::new();
		for (index, group) in groups.iter().enumerate() {
			for raw in &group.raw_keys {
				owner.insert(raw.as_str(), index);
				raw_keys.push(raw.clone());
			}
		}

		let mut per_group: Vec<HashMap<i64, u64>> = vec![HashMap::new(); groups.len()];
		if !raw_keys.is_empty() {
			query_params.push(("keys", clickhouse_array(&raw_keys)));
			let grouped_sql = format!(
				"
				SELECT
					intDiv(toUInt32(hour), {{step:UInt32}}) * {{step:UInt32}} AS bucket,
					{column} AS key,
					sum(downloads) AS value
				FROM download_facts_hourly
				WHERE {clause} AND {column} IN {{keys:Array(String)}}
				GROUP BY bucket, key
				",
				column = dimension.column(),
			);

			let rows: Vec<BucketRow> = clickhouse_rows(&grouped_sql, &query_params)
				.await
				.map_err(internal)?;

			for row in rows {
				let Some(&index) = owner.get(row.key.as_str()) else {
					continue;
				};

				*per_group[index].entry(row.bucket).or_default() += row.value;
			}
		}

		let mut other: HashMap<i64, u64> = totals.clone();
		for (group, points) in groups.iter().zip(&per_group) {
			for (bucket, value) in points {
				if let Some(remaining) = other.get_mut(bucket) {
					*remaining = remaining.saturating_sub(*value);
				}
			}

			series.push(series_json(&group.key, &group.label, &window, points));
		}

		if other.values().any(|value| *value > 0) {
			series.push(series_json("other", "Other", &window, &other));
		}

		Ok(response_json(Some(dimension), range, &window, series))
	})
	.await
}

fn series_json(key: &str, label: &str, window: &Window, values: &HashMap<i64, u64>) -> Value {
	let points: Vec<Value> = window
		.buckets()
		.map(|bucket| json!([bucket, values.get(&bucket).copied().unwrap_or(0)]))
		.collect();

	json!({ "key": key, "label": label, "points": points })
}

fn response_json(
	dimension: Option<Dimension>,
	range: Range,
	window: &Window,
	series: Vec<Value>,
) -> Value {
	json!({
		"by": dimension.map(|dimension| dimension.name()),
		"range": range.name(),
		"interval": window.interval(),
		"start": window.start,
		"end": window.end,
		"series": series,
	})
}
