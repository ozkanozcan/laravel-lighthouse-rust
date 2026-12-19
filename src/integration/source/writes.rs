//! Type erasure at registration keeps the data source independent of each model's input type.

use ::laravel::db::{self, Builder, FromRow, col};
use ::laravel::model::{self, CreateBuilder, Fill, Model, UpdateBuilder};
use ::laravel::{Error, Result};
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use super::{DynRow, bind, find};
use crate::datasource::Row;

type Save = fn(&str, Option<Json>, Row) -> BoxFuture<'_, Result<Option<Row>>>;

#[derive(Clone, Copy)]
pub(crate) struct ModelWrites {
    pub save: Save,
    pub delete: fn(Builder) -> BoxFuture<'static, Result<Vec<Row>>>,
    pub default_connection: bool,
}

impl ModelWrites {
    pub fn new<M: Model, I: DeserializeOwned + Fill<M> + 'static>() -> Self {
        Self {
            save: |key, id, values| Box::pin(save::<M, I>(key, id, values)),
            delete: |query| Box::pin(delete::<M>(query)),
            default_connection: M::META.connection.is_none(),
        }
    }
}

async fn save<M: Model, I: DeserializeOwned + Fill<M>>(
    key: &str,
    id: Option<Json>,
    mut values: Row,
) -> Result<Option<Row>> {
    let table = M::META.table;
    if key != M::META.key.name() {
        return Err(Error::msg(format!(
            "Mutation key does not match the registered model for {table}"
        )));
    }
    let input = |values| {
        serde_json::from_value::<I>(Json::Object(values))
            .map_err(|_| Error::msg(format!("Invalid {} mutation input", M::META.name)))
    };

    let model = if let Some(id) = id {
        let Some(mut model) = db::table(table)
            .filter(col(key).eq(bind(&id)))
            .lock_for_update()
            .first::<M>()
            .await?
        else {
            return Ok(None);
        };
        values.remove(key);
        UpdateBuilder::new(&mut model).fill(input(values)?).await?;
        model
    } else {
        if values.get(key).is_some_and(Json::is_null) {
            values.remove(key);
        }
        CreateBuilder::<M>::new().fill(input(values)?).await?
    };

    // Return the same database representation as a query, including defaults and hook changes.
    let id = serde_json::to_value(M::META.key.get(&model))?;
    find(table, key, &id).await
}

// Decode the model and the GraphQL result from the same filtered selection.
struct Selected<M>(M, Row);

impl<M: Model> FromRow for Selected<M> {
    fn from_row(row: &db::Row) -> Result<Self> {
        Ok(Self(M::from_row(row)?, DynRow::from_row(row)?.0))
    }
}

async fn delete<M: Model>(query: Builder) -> Result<Vec<Row>> {
    let selected = query.lock_for_update().get::<Selected<M>>().await?;
    let mut rows = Vec::with_capacity(selected.len());
    for Selected(model, row) in selected {
        // The generic implementation behind the generated Model::delete method.
        model::__delete(model).await?;
        rows.push(row);
    }
    Ok(rows)
}
