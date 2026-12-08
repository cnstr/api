use crate::{
	helpers::{find_repository, pg_client, responses, row_to_value},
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
pub struct PackagesParams {
	latest: Option<bool>,
}

/// Lists a repository's packages. By default every version is returned,
/// including ones the repository no longer lists (removed_at is set on
/// those); latest=true returns only each package's current latest.
pub async fn packages(slug: Path<String>, params: Query<PackagesParams>) -> impl IntoResponse {
	let client = match pg_client().await {
		Ok(client) => client,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(
				StatusCode::INTERNAL_SERVER_ERROR,
				"Failed to query database",
			);
		}
	};

	let repository = match find_repository(&client, &slug).await {
		Ok(Some(row)) => row,
		Ok(None) => return responses::error(StatusCode::NOT_FOUND, "Repository not found"),
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(
				StatusCode::INTERNAL_SERVER_ERROR,
				"Failed to query database",
			);
		}
	};

	let id: String = repository.get("id");
	let latest_only = params.latest.unwrap_or(false);

	let packages = match client
		.query(
			"
			SELECT * FROM package
			WHERE
				visible = true
				AND repository_id = $1
				AND ($2 = false OR latest_version = true)
			ORDER BY package_id, architecture
			",
			&[&id, &latest_only],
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
	};

	responses::data_with_count(
		StatusCode::OK,
		packages
			.iter()
			.map(|row| {
				let package_id: String = row.get("package_id");

				merge_json(
					row_to_value(row),
					json!({
						"refs": {
							"meta": format!("{}/jailbreak/package/{}", api_endpoint(), package_id),
							"repo": format!("{}/jailbreak/repository/{}", api_endpoint(), id),
						}
					}),
				)
			})
			.collect::<Vec<Value>>(),
		packages.len(),
	)
}

pub async fn packages_healthy() -> bool {
	let repository = match pg_client().await {
		Ok(pg_client) => {
			match pg_client
				.query(
					"
                        SELECT * FROM repository
                        WHERE
                            visible = true
                            AND id = 'chariz'
                        LIMIT 1
                    ",
					&[],
				)
				.await
			{
				Ok(rows) => rows,
				Err(_) => return false,
			}
		}
		Err(_) => return false,
	};

	if repository.len() == 0 {
		return false;
	}

	match pg_client().await {
		Ok(pg_client) => {
			match pg_client
				.query(
					"
                        SELECT * FROM package
                        WHERE
                            visible = true
                            AND repository_id = 'chariz'
                        LIMIT 1000
                    ",
					&[],
				)
				.await
			{
				Ok(_) => true,
				Err(_) => false,
			}
		}
		Err(_) => false,
	}
}
