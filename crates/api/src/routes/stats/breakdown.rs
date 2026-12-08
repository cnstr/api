use super::{
	bad_request, cached, internal, parse_limit, require_clickhouse, top_groups, Dimension,
	Filter, Range, Window,
};
use axum::{extract::Query, response::Response};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct BreakdownParams {
	by: Option<String>,
	range: Option<String>,
	limit: Option<u8>,
	repository: Option<String>,
	package: Option<String>,
}

/// Share of downloads by one dimension, for pie and bar panels
pub async fn breakdown(Query(params): Query<BreakdownParams>) -> Response {
	if let Err(response) = require_clickhouse() {
		return response;
	}

	let Some(by) = params.by.as_deref() else {
		return bad_request("Missing query parameter: 'by'");
	};

	let dimension = match Dimension::parse(by) {
		Ok(dimension) => dimension,
		Err(response) => return response,
	};

	let range = match Range::parse(params.range.as_deref()) {
		Ok(range) => range,
		Err(response) => return response,
	};

	let limit = match parse_limit(params.limit, 10, 25) {
		Ok(limit) => limit,
		Err(response) => return response,
	};

	let filter = match Filter::parse(params.repository.as_deref(), params.package.as_deref()).await
	{
		Ok(filter) => filter,
		Err(response) => return response,
	};

	let key = format!(
		"breakdown?by={}&range={}&limit={}&{}",
		dimension.name(),
		range.name(),
		limit,
		filter.cache_key()
	);

	cached(key, || async move {
		let window = Window::new(range);
		let (groups, total) = top_groups(dimension, &window, &filter, limit)
			.await
			.map_err(internal)?;

		let shown: u64 = groups.iter().map(|group| group.value).sum();
		let mut entries: Vec<Value> = groups
			.iter()
			.map(|group| {
				json!({
					"key": group.key,
					"label": group.label,
					"value": group.value,
				})
			})
			.collect();

		let other = total.saturating_sub(shown);
		if other > 0 {
			entries.push(json!({ "key": "other", "label": "Other", "value": other }));
		}

		Ok(json!({
			"by": dimension.name(),
			"range": range.name(),
			"start": window.start,
			"end": window.end,
			"total": total,
			"groups": entries,
		}))
	})
	.await
}
