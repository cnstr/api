use deadpool_postgres::{tokio_postgres::Row, Client};

/// Finds a visible repository by slug or alias, ignoring case. An exact slug
/// match wins over an alias. The row's id is the canonical slug. Dormant
/// repositories are hidden from listings but still resolve here, so their
/// pages can say they're unavailable.
pub async fn find_repository(
	client: &Client,
	slug: &str,
) -> Result<Option<Row>, deadpool_postgres::tokio_postgres::Error> {
	client
		.query_opt(
			"
			SELECT * FROM repository
			WHERE
				(visible = true OR dormant_since IS NOT NULL)
				AND (
					lower(id) = lower($1)
					OR lower($1) = ANY(SELECT lower(alias) FROM unnest(aliases) AS alias)
				)
			ORDER BY lower(id) = lower($1) DESC
			LIMIT 1
			",
			&[&slug],
		)
		.await
}
