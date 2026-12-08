use crate::utility::{load_runtime_config, ClickHouseConfig};
use anyhow::{anyhow, Result};
use reqwest::Client;
use serde::de::DeserializeOwned;
use std::{sync::OnceLock, time::Duration};

struct ClickHouse {
	http: Client,
	config: ClickHouseConfig,
}

static CLICKHOUSE: OnceLock<Option<ClickHouse>> = OnceLock::new();

fn clickhouse() -> Option<&'static ClickHouse> {
	CLICKHOUSE
		.get_or_init(|| {
			let config = load_runtime_config().clickhouse?;
			let http = Client::builder()
				.timeout(Duration::from_secs(10))
				.build()
				.ok()?;

			Some(ClickHouse { http, config })
		})
		.as_ref()
}

pub fn clickhouse_enabled() -> bool {
	clickhouse().is_some()
}

/// Runs a query and parses one row per JSON line. Read-only access is enforced
/// by giving the API a read-only ClickHouse user. Values only ever
/// reach the SQL as named parameters, referenced as {name:Type} in the query.
pub async fn clickhouse_rows<T: DeserializeOwned>(
	sql: &str,
	params: &[(&str, String)],
) -> Result<Vec<T>> {
	let Some(clickhouse) = clickhouse() else {
		return Err(anyhow!("clickhouse is not configured"));
	};

	let mut request = clickhouse
		.http
		.post(&clickhouse.config.url)
		.header("X-ClickHouse-User", &clickhouse.config.user)
		.header("X-ClickHouse-Key", &clickhouse.config.password)
		.header("X-ClickHouse-Database", &clickhouse.config.database)
		.query(&[
			("default_format", "JSONEachRow"),
			("output_format_json_quote_64bit_integers", "0"),
		])
		.body(sql.to_string());

	for (name, value) in params {
		request = request.query(&[(format!("param_{name}"), value)]);
	}

	let response = request.send().await?;
	let status = response.status();
	let body = response.text().await?;
	if !status.is_success() {
		return Err(anyhow!("clickhouse returned {}: {}", status, body.trim()));
	}

	let mut rows = Vec::new();
	for line in body.lines().filter(|line| !line.is_empty()) {
		rows.push(serde_json::from_str(line)?);
	}

	Ok(rows)
}

/// Formats a list as a ClickHouse Array(String) parameter value
pub fn clickhouse_array(values: &[String]) -> String {
	let quoted: Vec<String> = values
		.iter()
		.map(|value| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")))
		.collect();

	format!("[{}]", quoted.join(","))
}
