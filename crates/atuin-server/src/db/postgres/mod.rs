use async_trait::async_trait;
use atuin_common::db;
use atuin_common::db::PostgresDbUrl;
use atuin_domain::record::{EncryptedData, Record};
use easy_cast::Conv;
use sqlx::postgres::PgPoolOptions;

use super::models::User;
use super::{Database, DbError, DbResult, OrdinalBindingDialect};

const MIN_PG_VERSION: u32 = 14;

#[derive(Clone)]
pub struct Postgres {
    pool: sqlx::Pool<sqlx::postgres::Postgres>,
}

#[async_trait]
impl Database for Postgres {
    type Db = sqlx::postgres::Postgres;
    type Url = PostgresDbUrl;
    type Dialect = OrdinalBindingDialect;

    fn pool(&self) -> &sqlx::Pool<Self::Db> {
        &self.pool
    }

    #[tracing::instrument(skip_all)]
    async fn add_records(&self, user: &User, records: &[Record<EncryptedData>]) -> DbResult<()> {
        // One normal sync page per statement; larger uploads share the same transaction.
        const ROWS_PER_INSERT: usize = 100;
        if records.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for chunk in records.chunks(ROWS_PER_INSERT) {
            let mut query = sqlx::QueryBuilder::new(
                "INSERT INTO store (id, client_id, host, idx, timestamp, version, tag, data, cek, user_id) ",
            );
            query.push_values(chunk, |mut row, record| {
                row.push_bind(atuin_common::utils::uuid_v7())
                    .push_bind(record.id)
                    .push_bind(record.host.id)
                    .push_bind(i64::conv(record.idx))
                    .push_bind(i64::conv(record.timestamp))
                    .push_bind(record.version.as_str())
                    .push_bind(record.tag.as_str())
                    .push_bind(record.data.raw.as_str())
                    .push_bind(record.data.cek.as_str())
                    .push_bind(user.id);
            });
            query.push(" ON CONFLICT DO NOTHING");
            query.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn connect(url: PostgresDbUrl) -> DbResult<Self> {
        let pool = PgPoolOptions::new().max_connections(100).connect(url.as_str()).await?;

        // Call server_version_num to get the DB server's major version number
        // The call returns None for servers older than 8.x.
        let pg_major_version: u32 = pool
            .acquire()
            .await?
            .server_version_num()
            .ok_or(DbError::Other(eyre::Report::msg("could not get PostgreSQL version")))?
            / 10000;

        if pg_major_version < MIN_PG_VERSION {
            return Err(DbError::Other(eyre::Report::msg(format!(
                "unsupported PostgreSQL version {pg_major_version}, minimum required is \
                 {MIN_PG_VERSION}"
            ))));
        }

        db::migrate!(&pool, "src/db/postgres/migrations")
            .await
            .map_err(|error| DbError::Other(error.into()))?;

        Ok(Self { pool })
    }
}
