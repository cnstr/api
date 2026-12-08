use crate::helpers::{clickhouse_enabled, clickhouse_rows, find_repository, pg_client, responses};
use anyhow::Result;
use axum::{
	http::{header, StatusCode},
	response::{IntoResponse, Response},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::Value;
use std::{
	collections::HashMap,
	future::Future,
	sync::{Mutex, OnceLock},
};

mod breakdown;
mod devices;
mod stat;
mod timeseries;

pub use self::breakdown::*;
use self::devices::device_name;
pub use self::stat::*;
pub use self::timeseries::*;

// Cache entries live until the next wall-clock boundary rather than for a
// fixed time after each request, so every replica refreshes at the same
// moment and they mostly agree without making ranges lag behind "now"
const CACHE_WINDOW_SECONDS: i64 = 300;

// Groups smaller than this fold into "Other" so a rare device and iOS
// version combination can't single anyone out
const MIN_GROUP_SIZE: u64 = 10;

// Labeling drops repositories and packages we don't index, so pull more
// candidates than any limit to still fill the requested number of groups
const CANDIDATE_GROUPS: u32 = 500;

#[derive(Clone, Copy)]
pub enum Range {
	Day,
	Week,
	Month,
	Quarter,
	Year,
}

impl Range {
	fn parse(value: Option<&str>) -> Result<Self, Response> {
		match value.unwrap_or("30d") {
			"24h" => Ok(Range::Day),
			"7d" => Ok(Range::Week),
			"30d" => Ok(Range::Month),
			"90d" => Ok(Range::Quarter),
			"1y" => Ok(Range::Year),
			_ => Err(bad_request(
				"Query parameter 'range' must be one of 24h, 7d, 30d, 90d, 1y",
			)),
		}
	}

	fn name(self) -> &'static str {
		match self {
			Range::Day => "24h",
			Range::Week => "7d",
			Range::Month => "30d",
			Range::Quarter => "90d",
			Range::Year => "1y",
		}
	}

	fn seconds(self) -> i64 {
		match self {
			Range::Day => 86_400,
			Range::Week => 7 * 86_400,
			Range::Month => 30 * 86_400,
			Range::Quarter => 90 * 86_400,
			Range::Year => 365 * 86_400,
		}
	}

	/// Hourly buckets for short ranges, daily for the rest
	fn step(self) -> i64 {
		match self {
			Range::Day | Range::Week => 3_600,
			Range::Month | Range::Quarter | Range::Year => 86_400,
		}
	}
}

/// A UTC time span aligned to the range's bucket size. The current, partial
/// bucket is included so charts end at "now".
pub struct Window {
	pub start: i64,
	pub end: i64,
	pub step: i64,
}

impl Window {
	fn new(range: Range) -> Self {
		let step = range.step();
		let end = (Utc::now().timestamp() / step + 1) * step;

		Window {
			start: end - range.seconds(),
			end,
			step,
		}
	}

	/// The window of the same length right before this one
	fn previous(&self) -> Self {
		let length = self.end - self.start;

		Window {
			start: self.start - length,
			end: self.start,
			step: self.step,
		}
	}

	fn buckets(&self) -> impl Iterator<Item = i64> + '_ {
		(self.start..self.end).step_by(self.step as usize)
	}

	fn interval(&self) -> &'static str {
		match self.step {
			3_600 => "1h",
			_ => "1d",
		}
	}
}

#[derive(Clone, Copy, PartialEq)]
pub enum Dimension {
	Repository,
	Package,
	Client,
	Jailbreak,
	Distribution,
	Architecture,
	IosVersion,
	Device,
}

impl Dimension {
	fn parse(value: &str) -> Result<Self, Response> {
		match value {
			"repository" => Ok(Dimension::Repository),
			"package" => Ok(Dimension::Package),
			"client" => Ok(Dimension::Client),
			"jailbreak" => Ok(Dimension::Jailbreak),
			"distribution" => Ok(Dimension::Distribution),
			"architecture" => Ok(Dimension::Architecture),
			"ios_version" => Ok(Dimension::IosVersion),
			"device" => Ok(Dimension::Device),
			_ => Err(bad_request(
				"Query parameter 'by' must be one of repository, package, client, jailbreak, distribution, architecture, ios_version, device",
			)),
		}
	}

	fn name(self) -> &'static str {
		match self {
			Dimension::Repository => "repository",
			Dimension::Package => "package",
			Dimension::Client => "client",
			Dimension::Jailbreak => "jailbreak",
			Dimension::Distribution => "distribution",
			Dimension::Architecture => "architecture",
			Dimension::IosVersion => "ios_version",
			Dimension::Device => "device",
		}
	}

	/// Expression over download_facts_hourly. Only these fixed strings are
	/// ever formatted into SQL. Clients report some values in varying case
	/// (procursus, Procursus), so those are folded here.
	fn column(self) -> &'static str {
		match self {
			Dimension::Repository => "repository",
			Dimension::Package => "package_id",
			Dimension::Client => "lower(client)",
			Dimension::Jailbreak => "lower(jailbreak)",
			Dimension::Distribution => "lower(distribution)",
			Dimension::Architecture => "architecture",
			Dimension::IosVersion => "ios_version",
			Dimension::Device => "device",
		}
	}
}

/// Scopes statistics to one repository or package. Both are checked against
/// Postgres, which also keeps the cache's key space bounded.
pub struct Filter {
	repository: Option<String>,
	package: Option<String>,
}

impl Filter {
	async fn parse(repository: Option<&str>, package: Option<&str>) -> Result<Self, Response> {
		let mut filter = Filter {
			repository: None,
			package: None,
		};

		if repository.is_none() && package.is_none() {
			return Ok(filter);
		}

		let client = pg_client().await.map_err(internal)?;

		if let Some(slug) = repository {
			let row = find_repository(&client, slug)
				.await
				.map_err(|e| internal(e.into()))?;

			let Some(row) = row else {
				return Err(not_found("Repository not found"));
			};

			filter.repository = Some(normalize_uri(row.get("uri")));
		}

		if let Some(package_id) = package {
			let row = client
				.query_opt(
					"SELECT 1 FROM package WHERE package_id = $1 LIMIT 1",
					&[&package_id],
				)
				.await
				.map_err(|e| internal(e.into()))?;

			if row.is_none() {
				return Err(not_found("Package not found"));
			}

			filter.package = Some(package_id.to_string());
		}

		Ok(filter)
	}

	fn is_empty(&self) -> bool {
		self.repository.is_none() && self.package.is_none()
	}

	fn cache_key(&self) -> String {
		format!(
			"repository={}&package={}",
			self.repository.as_deref().unwrap_or(""),
			self.package.as_deref().unwrap_or("")
		)
	}
}

/// WHERE clause and parameters for facts within a window, plus any filter
fn facts_where(window: &Window, filter: &Filter) -> (String, Vec<(&'static str, String)>) {
	let mut clause =
		"hour >= toDateTime({start:UInt32}) AND hour < toDateTime({end:UInt32})".to_string();
	let mut params = vec![
		("start", window.start.to_string()),
		("end", window.end.to_string()),
	];

	if let Some(repository) = &filter.repository {
		clause.push_str(" AND repository = {repository:String}");
		params.push(("repository", repository.clone()));
	}

	if let Some(package) = &filter.package {
		clause.push_str(" AND package_id = {package:String}");
		params.push(("package", package.clone()));
	}

	(clause, params)
}

/// Mirrors the normalization download_facts_hourly applies to repository URIs
pub fn normalize_uri(uri: &str) -> String {
	let lower = uri.to_ascii_lowercase();
	let without_scheme = match lower.split_once("://") {
		Some((scheme, rest))
			if !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_lowercase()) =>
		{
			rest
		}
		_ => lower.as_str(),
	};

	without_scheme.trim_end_matches('/').to_string()
}

pub struct Group {
	pub key: String,
	pub label: String,
	pub value: u64,
	/// Rollup values that make up this group, e.g. "" and "unknown"
	pub raw_keys: Vec<String>,
}

#[derive(Deserialize)]
struct GroupRow {
	key: String,
	value: u64,
	total: u64,
}

/// The largest groups for a dimension, labeled, plus the overall total.
/// Whatever isn't returned (small, unindexed, past the limit) is what the
/// caller shows as "Other".
async fn top_groups(
	dimension: Dimension,
	window: &Window,
	filter: &Filter,
	limit: usize,
) -> Result<(Vec<Group>, u64)> {
	let (clause, params) = facts_where(window, filter);
	let sql = format!(
		"
		SELECT key, value, sum(value) OVER () AS total
		FROM (
			SELECT {column} AS key, sum(downloads) AS value
			FROM download_facts_hourly
			WHERE {clause}
			GROUP BY key
		)
		ORDER BY value DESC, key
		LIMIT {CANDIDATE_GROUPS}
		",
		column = dimension.column(),
	);

	let rows: Vec<GroupRow> = clickhouse_rows(&sql, &params).await?;
	let total = rows.first().map_or(0, |row| row.total);

	let raw_keys: Vec<String> = rows.iter().map(|row| row.key.clone()).collect();
	let labels = resolve_labels(dimension, &raw_keys).await?;

	let mut groups: Vec<Group> = Vec::new();
	let mut positions: HashMap<String, usize> = HashMap::new();
	for row in rows {
		let Some((key, label)) = labels.get(&row.key) else {
			continue;
		};

		if let Some(&position) = positions.get(key) {
			groups[position].value += row.value;
			groups[position].raw_keys.push(row.key);
			continue;
		}

		positions.insert(key.clone(), groups.len());
		groups.push(Group {
			key: key.clone(),
			label: label.clone(),
			value: row.value,
			raw_keys: vec![row.key],
		});
	}

	groups.retain(|group| group.value >= MIN_GROUP_SIZE);
	groups.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| a.key.cmp(&b.key)));
	groups.truncate(limit);

	Ok((groups, total))
}

/// Maps rollup values to an output key and label. Repositories and packages
/// we don't index are left out so they fold into "Other" rather than getting
/// named on a public page.
async fn resolve_labels(
	dimension: Dimension,
	raw_keys: &[String],
) -> Result<HashMap<String, (String, String)>> {
	let mut labels = HashMap::new();

	match dimension {
		Dimension::Repository => {
			let client = pg_client().await?;
			let rows = client
				.query("SELECT id, name, uri FROM repository WHERE visible", &[])
				.await?;

			let mut by_uri = HashMap::new();
			for row in &rows {
				let id: String = row.get("id");
				let name: Option<String> = row.get("name");
				let uri: String = row.get("uri");
				by_uri.insert(normalize_uri(&uri), (id.clone(), name.unwrap_or(id)));
			}

			for raw in raw_keys {
				if let Some(entry) = by_uri.get(raw) {
					labels.insert(raw.clone(), entry.clone());
				}
			}
		}

		Dimension::Package => {
			let client = pg_client().await?;
			let rows = client
				.query(
					"
					SELECT DISTINCT ON (package_id) package_id, name
					FROM package
					WHERE package_id = ANY($1) AND latest_version AND visible
					ORDER BY package_id, quality
					",
					&[&raw_keys],
				)
				.await?;

			for row in &rows {
				let package_id: String = row.get("package_id");
				let name: Option<String> = row.get("name");
				let label = name.unwrap_or(package_id.clone());
				labels.insert(package_id.clone(), (package_id, label));
			}
		}

		_ => {
			for raw in raw_keys {
				let value = raw.trim();
				let label = match dimension {
					Dimension::Device => device_name(value).unwrap_or(value),
					_ => value,
				};

				let entry = match value {
					"" | "unknown" | "none" => ("unknown".to_string(), "Unknown".to_string()),
					_ => (value.to_string(), label.to_string()),
				};

				labels.insert(raw.clone(), entry);
			}
		}
	}

	Ok(labels)
}

struct CacheEntry {
	window: i64,
	data: Value,
}

fn cache_window() -> (i64, i64) {
	let now = Utc::now().timestamp();
	let window = now / CACHE_WINDOW_SECONDS;
	let remaining = (window + 1) * CACHE_WINDOW_SECONDS - now;
	(window, remaining)
}

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
	static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
	CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serves a statistics response from the cache, or builds and caches it.
/// Errors are returned as-is and never cached.
async fn cached<F, Fut>(key: String, build: F) -> Response
where
	F: FnOnce() -> Fut,
	Fut: Future<Output = Result<Value, Response>>,
{
	let (window, _) = cache_window();
	if let Ok(cache) = cache().lock() {
		if let Some(entry) = cache.get(&key) {
			if entry.window == window {
				return ok(entry.data.clone());
			}
		}
	}

	let data = match build().await {
		Ok(data) => data,
		Err(response) => return response,
	};

	if let Ok(mut cache) = cache().lock() {
		cache.retain(|_, entry| entry.window == window);
		cache.insert(
			key,
			CacheEntry {
				window,
				data: data.clone(),
			},
		);
	}

	ok(data)
}

fn ok(data: Value) -> Response {
	// Downstream caches expire at the same boundary as ours
	let (_, remaining) = cache_window();
	let cache_control = format!("public, max-age={remaining}");

	let (status, body) = responses::data(StatusCode::OK, data);
	(status, [(header::CACHE_CONTROL, cache_control)], body).into_response()
}

fn require_clickhouse() -> Result<(), Response> {
	if clickhouse_enabled() {
		return Ok(());
	}

	Err(responses::error(StatusCode::SERVICE_UNAVAILABLE, "Statistics are unavailable").into_response())
}

fn bad_request(message: &str) -> Response {
	responses::error(StatusCode::BAD_REQUEST, message).into_response()
}

fn not_found(message: &str) -> Response {
	responses::error(StatusCode::NOT_FOUND, message).into_response()
}

fn internal(e: anyhow::Error) -> Response {
	eprintln!("[stats] Failed to build statistics: {}", e);
	responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query statistics")
		.into_response()
}

fn parse_limit(value: Option<u8>, default: u8, max: u8) -> Result<usize, Response> {
	let limit = value.unwrap_or(default);
	if !(1..=max).contains(&limit) {
		return Err(bad_request(&format!(
			"Query parameter 'limit' must be between 1 and {max}"
		)));
	}

	Ok(limit as usize)
}
