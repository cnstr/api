use crate::{
	helpers::{pg_client, responses, row_to_value},
	utility::{api_endpoint, merge_json, page_links},
};
use axum::{extract::Query, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct SearchParams {
	q: Option<String>,
	limit: Option<u8>,
	page: Option<u8>,
	unique: Option<bool>,
}

// Ranking happens entirely in SQL so pages stay consistent with each other.
//
// score = relevance * popularity boost * tier factor
//
// relevance: exact name/id hits, then name prefix, then full text rank
// (normalized to 0..1), then fuzzy name similarity to tolerate typos.
// popularity: package_stats.popularity is ln(1 + recent downloads), so it
// orders packages of similar relevance without burying exact matches.
// tier: the repository's computed search weight once core enforces ranking,
// otherwise a fixed factor per tier (lower numbers are more trusted).
//
// A package is ranked by its best matching copy, but every copy is returned and
// ordered by source (repository tier, then rootless, then slug), the same
// choice package lookup and multi lookup make. Only some copies may match the
// text (descriptions differ), which shouldn't decide where a package comes from.
//
// By default every architecture is its own row, as shipped clients (Sileo)
// take the first copy that suits the device. With unique=true only each
// package's preferred copy is returned. Either way, architectures lists every
// architecture the package is available for.
const SEARCH_QUERY: &str = r#"
	WITH input AS (
		SELECT
			$1::text AS raw,
			to_tsquery('simple', $2::text) AS tsq
	),
	hits AS (
		SELECT
			package.id,
			package.package_id,
			(
				(
					CASE
						WHEN lower(package.name) = input.raw OR lower(package.package_id) = input.raw THEN 1.0
						WHEN substring(lower(package.package_id) FROM '[^.]+$') = input.raw THEN 0.8
						WHEN starts_with(lower(package.name), input.raw) THEN 0.6
						ELSE 0.0
					END
					+ coalesce(ts_rank_cd(package.search_vector, input.tsq, 32), 0.0)
					+ 0.5 * word_similarity(input.raw, lower(coalesce(package.name, '')))
				)
				* (1.0 + 0.25 * coalesce(package_stats.popularity, 0.0))
				* coalesce(repository.search_weight, CASE package.quality
					WHEN 1 THEN 1.2
					WHEN 2 THEN 1.1
					WHEN 3 THEN 1.0
					ELSE 0.5
				END)
			)::float8 AS copy_rank
		FROM package
		CROSS JOIN input
		JOIN repository ON repository.id = package.repository_id
		LEFT JOIN package_stats ON package_stats.package_id = package.package_id
		WHERE
			package.visible
			AND package.latest_version
			AND repository.visible
			AND (
				package.search_vector @@ input.tsq
				OR input.raw <% lower(package.name)
			)
	),
	copies AS (
		SELECT
			package.*,
			package.package_id AS package,
			package.quality AS "repositoryTier",
			package.quality AS repositorytier,
			package.sileo_depiction AS "sileoDepiction",
			package.sileo_depiction AS sileodepiction,
			package.icon_url AS icon,
			package.header_url AS header,
			coalesce(package_stats.downloads_30d, 0) AS downloads,
			hits.copy_rank,
			(to_jsonb(repository) || jsonb_build_object(
				'slug', repository.id,
				'tier', repository.quality,
				'isBootstrap', repository.bootstrap
			)) AS repository
		FROM package
		JOIN repository ON repository.id = package.repository_id
		LEFT JOIN package_stats ON package_stats.package_id = package.package_id
		LEFT JOIN hits ON hits.id = package.id
		WHERE
			package.visible
			AND package.latest_version
			AND repository.visible
			AND package.package_id IN (SELECT package_id FROM hits)
	),
	ordered AS (
		SELECT
			copies.*,
			max(copy_rank) OVER (PARTITION BY package_id) AS rank,
			row_number() OVER (
				PARTITION BY package_id
				ORDER BY
					quality ASC,
					(architecture = 'iphoneos-arm64') DESC,
					repository_id,
					architecture
			) AS source_order,
			array_agg(architecture) OVER (PARTITION BY package_id) AS architectures
		FROM copies
	)
	SELECT *
	FROM ordered
	WHERE $5 = false OR source_order = 1
	ORDER BY rank DESC, package_id, source_order
	LIMIT $3 OFFSET $4
"#;

// Internal ranking columns that were never part of the response
const HIDDEN_COLUMNS: [&str; 2] = ["copy_rank", "source_order"];

/// Turns free text into an AND of prefix matches, so "new ter" finds
/// "NewTerm". Only alphanumerics survive, which keeps to_tsquery from
/// choking on user input. None means there is nothing to full text match.
fn prefix_tsquery(query: &str) -> Option<String> {
	let terms: Vec<String> = query
		.split(|c: char| !c.is_alphanumeric())
		.filter(|term| !term.is_empty())
		.map(|term| format!("{}:*", term))
		.collect();

	if terms.is_empty() {
		return None;
	}

	Some(terms.join(" & "))
}

pub async fn search(query: Query<SearchParams>) -> impl IntoResponse {
	let Some(q) = &query.q else {
		return responses::error(StatusCode::BAD_REQUEST, "Missing query parameter: \'q\'");
	};

	let q = q.trim().to_lowercase();
	if q.chars().count() < 2 {
		return responses::error(
			StatusCode::BAD_REQUEST,
			"Query parameter \'q\' must be at least 2 characters",
		);
	}

	let page = query.page.unwrap_or(1);
	if page < 1 {
		return responses::error(
			StatusCode::BAD_REQUEST,
			"Query parameter \'page\' must be greater than 0",
		);
	}

	let limit = query.limit.unwrap_or(100);
	if !(1..=250).contains(&limit) {
		return responses::error(
			StatusCode::BAD_REQUEST,
			"Query parameter \'limit\' must be between 1 and 250",
		);
	}

	// Widen before multiplying, u8 * u8 overflows past page 2
	let offset = (page as i64 - 1) * limit as i64;
	let tsquery = prefix_tsquery(&q);

	let pg_client = match pg_client().await {
		Ok(pg_client) => pg_client,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(
				StatusCode::INTERNAL_SERVER_ERROR,
				"Failed to query database",
			);
		}
	};

	let rows = match pg_client
		.query(
			SEARCH_QUERY,
			&[&q, &tsquery, &(limit as i64), &offset, &query.unique.unwrap_or(false)],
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

	let packages = rows
		.iter()
		.map(|row| {
			let package_id: String = row.get("package_id");
			let repository_id: String = row.get("repository_id");

			// row_to_value skips jsonb, so attach the repository by hand
			let repository: Value = row.get("repository");
			let architectures: Vec<String> = row.get("architectures");
			let mut value = row_to_value(row);
			value["repository"] = repository;

			// One entry per architecture row, so dedupe while keeping order
			let mut unique_architectures = architectures;
			unique_architectures.sort();
			unique_architectures.dedup();
			value["architectures"] = json!(unique_architectures);

			if let Some(object) = value.as_object_mut() {
				for column in HIDDEN_COLUMNS {
					object.remove(column);
				}
			}

			merge_json(
				value,
				json!({
					"refs": {
						"meta": format!("{}/jailbreak/package/{}", api_endpoint(), package_id),
						"repo": format!("{}/jailbreak/repository/{}", api_endpoint(), repository_id),
					}
				}),
			)
		})
		.collect::<Vec<Value>>();

	let next = packages.len() == limit as usize;
	let (prev_page, next_page) = page_links("/jailbreak/package/search", page, next);

	responses::data_with_count_and_refs(
		StatusCode::OK,
		&packages,
		packages.len(),
		json!({
			"nextPage": next_page,
			"previousPage": prev_page,
		}),
	)
}

pub async fn search_healthy() -> bool {
	let Ok(pg_client) = pg_client().await else {
		return false;
	};

	let tsquery = prefix_tsquery("crane");
	pg_client
		.query(SEARCH_QUERY, &[&"crane", &tsquery, &1_i64, &0_i64, &false])
		.await
		.is_ok()
}
