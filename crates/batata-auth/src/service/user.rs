//! User service

use batata_api::Page;
use batata_common::error::BatataError;
use batata_persistence::entity::users;
use batata_persistence::sea_orm::sea_query::Asterisk;
use batata_persistence::sea_orm::*;

use crate::model::User;

/// Look up a single user by username.
pub async fn find_by_username(
    db: &DatabaseConnection,
    username: &str,
) -> anyhow::Result<Option<User>> {
    let user = users::Entity::find()
        .filter(users::Column::Username.eq(username))
        .one(db)
        .await?
        .map(User::from);

    Ok(user)
}

/// Query users filtered by username, paginated.
pub async fn search_page(
    db: &DatabaseConnection,
    username: &str,
    page_no: u64,
    page_size: u64,
    accurate: bool,
) -> anyhow::Result<Page<User>> {
    let mut count_select = users::Entity::find();
    let mut query_select = users::Entity::find().columns([users::Column::Username]);

    if !username.is_empty() {
        if accurate {
            count_select = count_select.filter(users::Column::Username.eq(username));
            query_select = query_select.filter(users::Column::Username.eq(username));
        } else {
            count_select = count_select.filter(users::Column::Username.contains(username));
            query_select = query_select.filter(users::Column::Username.contains(username));
        }
    }

    let total_count = count_select
        .select_only()
        .column_as(prelude::Expr::col(Asterisk).count(), "count")
        .into_tuple::<i64>()
        .one(db)
        .await?
        .unwrap_or_default() as u64;

    if total_count > 0 {
        let offset = (page_no - 1) * page_size;
        // Use into_iter() instead of iter() to avoid cloning
        let page_items = query_select
            .offset(offset)
            .limit(page_size)
            .all(db)
            .await?
            .into_iter()
            .map(User::from)
            .collect();

        return Ok(Page::<User>::new(
            total_count,
            page_no,
            page_size,
            page_items,
        ));
    }

    Ok(Page::<User>::default())
}

/// Return the usernames that contain the given substring.
pub async fn search(db: &DatabaseConnection, username: &str) -> anyhow::Result<Vec<String>> {
    // Use into_tuple to directly fetch only username column, avoiding full model deserialization
    let users = users::Entity::find()
        .select_only()
        .column(users::Column::Username)
        .filter(users::Column::Username.contains(username))
        .into_tuple::<String>()
        .all(db)
        .await?;

    Ok(users)
}

/// Create a new local user with a bcrypt-hashed password (enabled by default).
pub async fn create(db: &DatabaseConnection, username: &str, password: &str) -> anyhow::Result<()> {
    let password = password.to_string();
    let hashed_password = batata_common::blocking::run_blocking(move || {
        bcrypt::hash(&password, 10u32)
            .map_err(|e| anyhow::anyhow!("Failed to hash password: {}", e))
    })
    .await?;
    let entity = users::ActiveModel {
        username: Set(username.to_string()),
        password: Set(hashed_password),
        enabled: Set(true),
        source: Set(Some(crate::model::USER_SOURCE_LOCAL.to_string())),
    };

    users::Entity::insert(entity).exec(db).await?;

    Ok(())
}

/// Replace a user's password with a fresh bcrypt hash, if the user exists.
pub async fn update(
    db: &DatabaseConnection,
    username: &str,
    new_password: &str,
) -> anyhow::Result<()> {
    match users::Entity::find_by_id(username).one(db).await? {
        Some(entity) => {
            let mut user: users::ActiveModel = entity.into();

            let new_password = new_password.to_string();
            let hashed_password = batata_common::blocking::run_blocking(move || {
                bcrypt::hash(&new_password, 10u32)
                    .map_err(|e| anyhow::anyhow!("Failed to hash password: {}", e))
            })
            .await?;
            user.password = Set(hashed_password);

            user.update(db).await?;

            Ok(())
        }
        None => Err(BatataError::UserNotExist(username.to_string()).into()),
    }
}

/// Delete a user by username, if the user exists.
pub async fn delete(db: &DatabaseConnection, username: &str) -> anyhow::Result<()> {
    match users::Entity::find_by_id(username).one(db).await? {
        Some(entity) => {
            entity.delete(db).await?;
            Ok(())
        }
        None => Err(BatataError::UserNotExist(username.to_string()).into()),
    }
}
