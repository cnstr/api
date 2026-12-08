use crate::{
	helpers::{find_repository, pg_client, responses, row_to_value},
	utility::{api_endpoint, merge_json},
};
use axum::{extract::Path, http::StatusCode, response::IntoResponse};
use serde_json::json;

/// Looks up a repository by slug or alias, in any case. The response's id is
/// the canonical slug, for clients that want to redirect to it.
pub async fn lookup(slug: Path<String>) -> impl IntoResponse {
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

	let row = match find_repository(&client, &slug).await {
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

	let id: String = row.get("id");
	let repository = merge_json(
		row_to_value(&row),
		json!({
			"refs": {
				"packages": format!("{}/jailbreak/repository/{}/packages", api_endpoint(), id),
			}
		}),
	);

	responses::data(StatusCode::OK, repository)
}

pub async fn lookup_healthy() -> bool {
	match pg_client().await {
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
				Ok(_) => true,
				Err(_) => false,
			}
		}
		Err(_) => false,
	}
}
