use crate::{
	helpers::{pg_client, responses, row_to_value},
	utility::{api_endpoint, merge_json},
};
use axum::{
	extract::{Path, Query},
	http::StatusCode,
	response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct LookupParams {
	latest: Option<bool>,
}

/// Every visible copy of a package, best first: latest versions, then the
/// most trusted repository. Versions a repository no longer lists are kept,
/// last, with removed_at set. latest=true drops older versions.
pub async fn lookup(package: Path<String>, params: Query<LookupParams>) -> impl IntoResponse {
	let latest_only = params.latest.unwrap_or(false);

	let packages = match pg_client().await {
		Ok(pg_client) => {
			match pg_client
				.query(
					"
					SELECT * FROM package
					WHERE
						visible = true
						AND package_id = $1
						AND ($2 = false OR latest_version = true)
					ORDER BY
						latest_version DESC,
						(removed_at IS NULL) DESC,
						quality ASC,
						(architecture = 'iphoneos-arm64') DESC,
						repository_id,
						architecture
					",
					&[&package.to_string(), &latest_only],
				)
				.await
			{
				Ok(rows) => rows,
				Err(e) => {
					eprintln!("[db] Failed to query database: {}", e);
					return responses::error(
						StatusCode::INTERNAL_SERVER_ERROR,
						"Failed to query database",
					);
				}
			}
		}
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(
				StatusCode::INTERNAL_SERVER_ERROR,
				"Failed to query database",
			);
		}
	};

	if packages.is_empty() {
		return responses::error(StatusCode::NOT_FOUND, "Package not found");
	}

	responses::data_with_count(
		StatusCode::OK,
		packages
			.iter()
			.map(|row| {
				let id: String = row.get("repository_id");
				merge_json(
					row_to_value(row),
					json!({
						"refs": {
							"repo": format!("{}/jailbreak/repository/{}", api_endpoint(), id)
						}
					}),
				)
			})
			.collect::<Vec<Value>>(),
		packages.len(),
	)
}

pub async fn lookup_healthy() -> bool {
	match pg_client().await {
		Ok(pg_client) => {
			let rows = pg_client
				.query(
					"
                        SELECT * FROM package
                        WHERE
                            visible = true
                            AND package_id = 'ws.hbang.common'
                        ORDER BY
                            latest_version DESC,
                            quality ASC
                    ",
					&[],
				)
				.await;

			match rows {
				Ok(_) => true,
				Err(_) => false,
			}
		}
		Err(_) => false,
	}
}
