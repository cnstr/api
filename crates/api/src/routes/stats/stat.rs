use super::{
	bad_request, cached, facts_where, internal, require_clickhouse, Filter, Range, Window,
};
use crate::helpers::{clickhouse_rows, pg_client};
use axum::{extract::Query, response::Response};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct StatParams {
	metric: Option<String>,
	range: Option<String>,
	repository: Option<String>,
	package: Option<String>,
}

#[derive(Clone, Copy)]
enum Metric {
	Downloads,
	Packages,
	IndexedPackages,
	IndexedRepositories,
}

impl Metric {
	fn parse(value: &str) -> Option<Self> {
		match value {
			"downloads" => Some(Metric::Downloads),
			"packages" => Some(Metric::Packages),
			"indexed_packages" => Some(Metric::IndexedPackages),
			"indexed_repositories" => Some(Metric::IndexedRepositories),
			_ => None,
		}
	}

	fn name(self) -> &'static str {
		match self {
			Metric::Downloads => "downloads",
			Metric::Packages => "packages",
			Metric::IndexedPackages => "indexed_packages",
			Metric::IndexedRepositories => "indexed_repositories",
		}
	}

	fn is_download_metric(self) -> bool {
		matches!(self, Metric::Downloads | Metric::Packages)
	}
}

#[derive(Deserialize)]
struct StatRow {
	value: u64,
	previous: u64,
}

/// A single number for stat panels. Download metrics also return the value
/// for the period before, so the panel can show a change.
pub async fn stat(Query(params): Query<StatParams>) -> Response {
	let Some(metric) = params.metric.as_deref() else {
		return bad_request("Missing query parameter: 'metric'");
	};

	let Some(metric) = Metric::parse(metric) else {
		return bad_request(
			"Query parameter 'metric' must be one of downloads, packages, indexed_packages, indexed_repositories",
		);
	};

	let range = match Range::parse(params.range.as_deref()) {
		Ok(range) => range,
		Err(response) => return response,
	};

	let filter = match Filter::parse(params.repository.as_deref(), params.package.as_deref()).await
	{
		Ok(filter) => filter,
		Err(response) => return response,
	};

	if !metric.is_download_metric() {
		if !filter.is_empty() {
			return bad_request("Filters are only supported for download metrics");
		}

		let key = format!("stat?metric={}", metric.name());
		return cached(key, || indexed_stat(metric)).await;
	}

	if let Err(response) = require_clickhouse() {
		return response;
	}

	let key = format!(
		"stat?metric={}&range={}&{}",
		metric.name(),
		range.name(),
		filter.cache_key()
	);

	cached(key, || async move {
		let window = Window::new(range);
		let previous = window.previous();

		// One scan over both periods, split by the current window's start
		let spanning = Window {
			start: previous.start,
			end: window.end,
			step: window.step,
		};

		let (clause, mut query_params) = facts_where(&spanning, &filter);
		query_params.push(("current", window.start.to_string()));

		let aggregate = match metric {
			Metric::Packages => "uniqExactIf",
			_ => "sumIf",
		};
		let argument = match metric {
			Metric::Packages => "package_id",
			_ => "downloads",
		};

		let sql = format!(
			"
			SELECT
				{aggregate}({argument}, hour >= toDateTime({{current:UInt32}})) AS value,
				{aggregate}({argument}, hour < toDateTime({{current:UInt32}})) AS previous
			FROM download_facts_hourly
			WHERE {clause}
			"
		);

		let rows: Vec<StatRow> = clickhouse_rows(&sql, &query_params)
			.await
			.map_err(internal)?;

		let (value, previous) = rows
			.first()
			.map_or((0, 0), |row| (row.value, row.previous));

		Ok(json!({
			"metric": metric.name(),
			"range": range.name(),
			"value": value,
			"previous": previous,
		}))
	})
	.await
}

/// Counts from the index itself, which have no history to compare against
async fn indexed_stat(metric: Metric) -> Result<Value, Response> {
	let sql = match metric {
		Metric::IndexedRepositories => "SELECT count(*) AS value FROM repository WHERE visible",
		_ => "SELECT count(DISTINCT package_id) AS value FROM package WHERE latest_version AND visible",
	};

	let client = pg_client().await.map_err(internal)?;
	let row = client
		.query_one(sql, &[])
		.await
		.map_err(|e| internal(e.into()))?;

	let value: i64 = row.get("value");
	Ok(json!({
		"metric": metric.name(),
		"range": null,
		"value": value,
		"previous": null,
	}))
}
