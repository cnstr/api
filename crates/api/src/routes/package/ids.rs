use crate::{
	helpers::{pg_client, responses, row_to_value},
	utility::api_endpoint,
};
use axum::{extract::Query, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct IdsParams {
	after: Option<String>,
	limit: Option<u16>,
}

/// Every visible package ID once, in order, for sitemaps and crawlers. Pages
/// by the last ID seen so pages stay stable while packages change.
pub async fn ids(query: Query<IdsParams>) -> impl IntoResponse {
	let limit = query.limit.unwrap_or(5000);
	if !(1..=10000).contains(&limit) {
		return responses::error(
			StatusCode::BAD_REQUEST,
			"Query parameter 'limit' must be between 1 and 10000",
		);
	}

	let after = query.after.clone().unwrap_or_default();
	let client = match pg_client().await {
		Ok(client) => client,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	// The repository is the one search and package lookup would pick first
	let rows = match client
		.query(
			"
			SELECT
				package.package_id,
				(array_agg(
					package.repository_id
					ORDER BY package.quality, (package.architecture = 'iphoneos-arm64') DESC, package.repository_id
				))[1] AS repository_id,
				max(package.updated_at) AS updated_at
			FROM package
			JOIN repository ON repository.id = package.repository_id
			WHERE
				package.visible
				AND package.latest_version
				AND repository.visible
				AND package.package_id > $1
			GROUP BY package.package_id
			ORDER BY package.package_id
			LIMIT $2
			",
			&[&after, &(limit as i64)],
		)
		.await
	{
		Ok(rows) => rows,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	let packages: Vec<Value> = rows.iter().map(row_to_value).collect();
	let next = match rows.last() {
		Some(row) if rows.len() == limit as usize => {
			let last: String = row.get("package_id");
			let mut url = match url::Url::parse(&format!("{}/jailbreak/package/ids", api_endpoint())) {
				Ok(url) => url,
				Err(_) => return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid API endpoint"),
			};

			url.query_pairs_mut()
				.append_pair("after", &last)
				.append_pair("limit", &limit.to_string());
			Some(url.to_string())
		}
		_ => None,
	};

	responses::data_with_count_and_refs(
		StatusCode::OK,
		&packages,
		packages.len(),
		json!({ "nextPage": next }),
	)
}
