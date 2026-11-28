//! Runs against a real database: MySQL or MariaDB, PostgreSQL or SQLite. Set `ORBIT_DATABASE_URL`
//! to a test database, such as `mysql://user@127.0.0.1:3306/orbit_test`. The tests are skipped
//! with a notice when it is not set. Each test uses its own table and drops it at the end.

mod common;

use orbit_orm::{Database, Direction, Error, Model, Operator, Query, Value, raw};
use sqlx::{FromRow, Row};

async fn connect() -> Option<Database> {
    let url = common::url()?;
    Some(Database::connect(&url).await.expect("connects"))
}

/// A row decoded from the columns every test table has. The id, title and views columns are the
/// same on every database, so one generic impl serves them all.
fn decode<'r, R>(row: &'r R) -> Result<(i64, String, Option<i64>), sqlx::Error>
where
    R: Row,
    &'r str: sqlx::ColumnIndex<R>,
    i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    Option<i64>: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    Ok((
        row.try_get("id")?,
        row.try_get("title")?,
        row.try_get("views")?,
    ))
}

/// The primary key of a test row, to compare the rows a query returned.
trait HasId {
    fn id(&self) -> i64;
}

/// Declares a row type and its model on the given table.
macro_rules! model {
    ($name:ident, $table:literal) => {
        #[derive(Debug, PartialEq)]
        struct $name {
            id: i64,
            title: String,
            views: Option<i64>,
        }

        impl<'r, R> FromRow<'r, R> for $name
        where
            R: Row,
            &'r str: sqlx::ColumnIndex<R>,
            i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
            String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
            Option<i64>: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
        {
            fn from_row(row: &'r R) -> Result<Self, sqlx::Error> {
                let (id, title, views) = decode(row)?;
                Ok(Self { id, title, views })
            }
        }

        impl Model for $name {
            const TABLE: &'static str = $table;
            const FILLABLE: &'static [&'static str] = &["title", "views"];
        }

        impl HasId for $name {
            fn id(&self) -> i64 {
                self.id
            }
        }
    };
}

model!(Find, "orbit_query_find");
model!(FindOrFail, "orbit_query_find_or_fail");
model!(First, "orbit_query_first");
model!(Get, "orbit_query_get");
model!(Where, "orbit_query_where");
model!(Count, "orbit_query_count");
model!(Typed, "orbit_query_typed");
model!(Insert, "orbit_query_insert");
model!(Update, "orbit_query_update");
model!(Delete, "orbit_query_delete");
model!(Inject, "orbit_query_inject");
model!(BadTable, "orbit`bad");

async fn setup(db: &Database, table: &str) {
    common::drop_tables(db, &[table]).await;
    common::exec(
        db,
        &format!(
            "CREATE TABLE `{table}` (
                id BIGINT AUTO_INCREMENT PRIMARY KEY,
                title VARCHAR(255) NOT NULL,
                views BIGINT NULL
            )"
        ),
    )
    .await;
}

async fn teardown(db: &Database, table: &str) {
    common::drop_tables(db, &[table]).await;
}

async fn seed(db: &Database, table: &str, rows: &[(i64, &str, Option<i64>)]) {
    seed_rows(db, table, rows).await;
    // PostgreSQL's sequence does not move when ids are given, so the next generated id would
    // clash with a seeded row. MySQL and SQLite advance their counters on their own.
    if common::on_postgres(db.driver()) {
        common::exec(
            db,
            &format!(
                "SELECT setval(pg_get_serial_sequence('{table}', 'id'), \
                 COALESCE((SELECT MAX(id) FROM `{table}`), 1))"
            ),
        )
        .await;
    }
}

async fn seed_rows(db: &Database, table: &str, rows: &[(i64, &str, Option<i64>)]) {
    for (id, title, views) in rows {
        raw::execute(
            db,
            &common::sql(
                db.driver(),
                &format!("INSERT INTO `{table}` (id, title, views) VALUES (?, ?, ?)"),
            ),
            &[Value::from(*id), Value::from(*title), Value::from(*views)],
        )
        .await
        .expect("seeds a row");
    }
}

fn row(id: i64, title: &'static str, views: Option<i64>) -> (i64, &'static str, Option<i64>) {
    (id, title, views)
}

#[tokio::test]
async fn find_returns_the_row_or_none() {
    let Some(db) = connect().await else { return };
    setup(&db, Find::TABLE).await;
    seed(&db, Find::TABLE, &[(1, "first", Some(10))]).await;

    let found = Find::query().find(&db, 1).await.expect("finds");
    assert_eq!(
        found,
        Some(Find {
            id: 1,
            title: "first".into(),
            views: Some(10),
        })
    );
    assert_eq!(Find::query().find(&db, 99).await.expect("finds"), None);

    teardown(&db, Find::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn find_or_fail_errors_with_the_table_name() {
    let Some(db) = connect().await else { return };
    setup(&db, FindOrFail::TABLE).await;
    seed(&db, FindOrFail::TABLE, &[(1, "first", None)]).await;

    let found = FindOrFail::query()
        .find_or_fail(&db, 1)
        .await
        .expect("finds");
    assert_eq!(found.title, "first");

    let err = FindOrFail::query()
        .find_or_fail(&db, 99)
        .await
        .expect_err("a missing row is an error");
    assert!(matches!(
        err,
        Error::NotFound {
            table: "orbit_query_find_or_fail"
        }
    ));

    teardown(&db, FindOrFail::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn first_returns_the_row_in_the_order_given() {
    let Some(db) = connect().await else { return };
    setup(&db, First::TABLE).await;
    assert_eq!(First::query().first(&db).await.expect("queries"), None);

    seed(
        &db,
        First::TABLE,
        &[row(3, "c", None), row(1, "a", None), row(2, "b", None)],
    )
    .await;

    // Without order_by, first() has no order, so the row is one of the three.
    let any = First::query().first(&db).await.expect("queries");
    assert!(any.is_some());

    let first = Query::<First>::table()
        .order_by("id", Direction::Asc)
        .first(&db)
        .await
        .expect("queries");
    assert_eq!(first.map(|r| r.id), Some(1));

    let last = Query::<First>::table()
        .order_by("id", Direction::Desc)
        .first(&db)
        .await
        .expect("queries");
    assert_eq!(last.map(|r| r.id), Some(3));

    let first_or_fail = Query::<First>::table()
        .order_by("id", Direction::Asc)
        .first_or_fail(&db)
        .await
        .expect("finds");
    assert_eq!(first_or_fail.id, 1);

    teardown(&db, First::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn get_applies_where_order_limit_and_offset() {
    let Some(db) = connect().await else { return };
    setup(&db, Get::TABLE).await;
    seed(
        &db,
        Get::TABLE,
        &[
            row(1, "one", Some(1)),
            row(2, "two", Some(2)),
            row(3, "three", Some(3)),
            row(4, "four", Some(4)),
            row(5, "five", Some(5)),
        ],
    )
    .await;

    let all = Get::query().get(&db).await.expect("queries");
    assert_eq!(all.len(), 5);

    let page = Query::<Get>::table()
        .where_op("views", Operator::Ge, 2)
        .order_by("views", Direction::Desc)
        .limit(2)
        .offset(1)
        .get(&db)
        .await
        .expect("queries");
    let ids: Vec<i64> = page.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![4, 3]);

    let selected = Query::<Get>::table()
        .select(&["id", "title", "views"])
        .where_eq("title", "one")
        .get(&db)
        .await
        .expect("queries");
    assert_eq!(selected.len(), 1);

    teardown(&db, Get::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn where_in_where_null_and_where_not_null() {
    let Some(db) = connect().await else { return };
    setup(&db, Where::TABLE).await;
    seed(
        &db,
        Where::TABLE,
        &[row(1, "a", None), row(2, "b", Some(2)), row(3, "c", None)],
    )
    .await;

    let listed = Query::<Where>::table()
        .where_in("id", [1, 3])
        .order_by("id", Direction::Asc)
        .get(&db)
        .await
        .expect("queries");
    assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 3]);

    let none = Query::<Where>::table()
        .where_in("id", Vec::<i64>::new())
        .get(&db)
        .await
        .expect("queries");
    assert!(none.is_empty());

    let nulls = Query::<Where>::table()
        .where_null("views")
        .order_by("id", Direction::Asc)
        .get(&db)
        .await
        .expect("queries");
    assert_eq!(nulls.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 3]);

    let by_eq_null = Query::<Where>::table()
        .where_eq("views", None::<i64>)
        .count(&db)
        .await
        .expect("queries");
    assert_eq!(by_eq_null, 2);

    let set = Query::<Where>::table()
        .where_not_null("views")
        .get(&db)
        .await
        .expect("queries");
    assert_eq!(set.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);

    teardown(&db, Where::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn count_and_exists() {
    let Some(db) = connect().await else { return };
    setup(&db, Count::TABLE).await;
    seed(
        &db,
        Count::TABLE,
        &[row(1, "a", None), row(2, "b", Some(2)), row(3, "c", None)],
    )
    .await;

    assert_eq!(Count::query().count(&db).await.expect("counts"), 3);
    assert_eq!(
        Query::<Count>::table()
            .where_null("views")
            .count(&db)
            .await
            .expect("counts"),
        2
    );
    assert!(
        Count::query()
            .where_eq("id", 2)
            .exists(&db)
            .await
            .expect("checks")
    );
    assert!(
        !Count::query()
            .where_eq("id", 9)
            .exists(&db)
            .await
            .expect("checks")
    );

    teardown(&db, Count::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn insert_returns_the_auto_increment_id() {
    let Some(db) = connect().await else { return };
    setup(&db, Insert::TABLE).await;

    let first = Insert::query()
        .insert(&db, &[("title", "hello".into()), ("views", Value::from(7))])
        .await
        .expect("inserts");
    let second = Insert::query()
        .insert(&db, &[("title", "it's \"quoted\"".into())])
        .await
        .expect("inserts");
    assert_eq!((first, second), (1, 2));

    let saved = Insert::query().find(&db, 2).await.expect("finds");
    assert_eq!(
        saved,
        Some(Insert {
            id: 2,
            title: "it's \"quoted\"".into(),
            views: None,
        })
    );

    let not_fillable = Insert::query()
        .insert(&db, &[("id", Value::from(50))])
        .await
        .expect_err("id is not fillable");
    assert!(matches!(not_fillable, Error::NotFillable { .. }));

    teardown(&db, Insert::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn update_changes_only_the_matching_rows() {
    let Some(db) = connect().await else { return };
    setup(&db, Update::TABLE).await;
    seed(
        &db,
        Update::TABLE,
        &[
            row(1, "a", Some(1)),
            row(2, "b", Some(5)),
            row(3, "c", Some(9)),
        ],
    )
    .await;

    let changed = Query::<Update>::table()
        .where_op("views", Operator::Lt, 5)
        .update(&db, &[("title", "small".into())])
        .await
        .expect("updates");
    assert_eq!(changed, 1);

    let rows = Update::query()
        .order_by("id", Direction::Asc)
        .get(&db)
        .await
        .expect("queries");
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, vec!["small", "b", "c"]);

    let none = Update::query()
        .update(&db, &[])
        .await
        .expect("an empty update is a no-op");
    assert_eq!(none, 0);

    teardown(&db, Update::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn delete_removes_only_the_matching_rows() {
    let Some(db) = connect().await else { return };
    setup(&db, Delete::TABLE).await;
    seed(
        &db,
        Delete::TABLE,
        &[row(1, "a", None), row(2, "b", Some(2)), row(3, "c", None)],
    )
    .await;

    let removed = Query::<Delete>::table()
        .where_null("views")
        .delete(&db)
        .await
        .expect("deletes");
    assert_eq!(removed, 2);
    assert_eq!(Delete::query().count(&db).await.expect("counts"), 1);

    teardown(&db, Delete::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn values_are_bound_not_spliced() {
    let Some(db) = connect().await else { return };
    setup(&db, Inject::TABLE).await;
    seed(&db, Inject::TABLE, &[row(1, "alice", Some(1))]).await;

    let attack = "x' OR '1'='1";
    let matched = Query::<Inject>::table()
        .where_eq("title", attack)
        .count(&db)
        .await
        .expect("queries");
    assert_eq!(matched, 0);

    let payload = "O'Brien \"x\"; DROP TABLE orbit_query_inject; --";
    Inject::query()
        .insert(&db, &[("title", payload.into())])
        .await
        .expect("inserts");
    let saved = Inject::query().find(&db, 2).await.expect("finds");
    assert_eq!(saved.map(|r| r.title), Some(payload.to_owned()));
    assert_eq!(Inject::query().count(&db).await.expect("counts"), 2);

    teardown(&db, Inject::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn an_invalid_identifier_is_rejected() {
    let Some(db) = connect().await else { return };

    let empty = Find::query()
        .where_eq("", 1)
        .get(&db)
        .await
        .expect_err("empty");
    assert!(matches!(empty, Error::InvalidIdentifier(ref name) if name.is_empty()));

    let with_tick = Find::query()
        .where_eq("bad`column", 1)
        .get(&db)
        .await
        .expect_err("backtick");
    assert!(matches!(with_tick, Error::InvalidIdentifier(ref name) if name == "bad`column"));

    let bad_order = Find::query()
        .order_by("a`b", Direction::Asc)
        .first(&db)
        .await
        .expect_err("backtick in order_by");
    assert!(matches!(bad_order, Error::InvalidIdentifier(_)));

    let bad_table = BadTable::query()
        .count(&db)
        .await
        .expect_err("backtick in table");
    assert!(matches!(bad_table, Error::InvalidIdentifier(ref name) if name == "orbit`bad"));

    db.close().await;
}

model!(OrOne, "orbit_query_or_one");
model!(OrTwo, "orbit_query_or_two");
model!(OrThree, "orbit_query_or_three");
model!(GroupOne, "orbit_query_group_one");
model!(GroupTwo, "orbit_query_group_two");

/// Creates the table of a grouped-condition test and seeds it with the rows that the tests
/// filter: (id, title, views).
async fn seed_group<M: Model>(db: &Database) {
    setup(db, M::TABLE).await;
    seed(
        db,
        M::TABLE,
        &[
            row(1, "a", Some(1)),
            row(2, "b", Some(5)),
            row(3, "c", Some(9)),
            row(4, "c", Some(1)),
            row(5, "d", None),
        ],
    )
    .await;
}

/// The ids of the rows a query returns, in id order.
async fn ids<M: Model + HasId>(query: Query<M>, db: &Database) -> Vec<i64> {
    let rows = query
        .order_by("id", Direction::Asc)
        .get(db)
        .await
        .expect("queries");
    rows.iter().map(HasId::id).collect()
}

#[tokio::test]
async fn or_where_adds_an_alternative() {
    let Some(db) = connect().await else { return };
    seed_group::<OrOne>(&db).await;
    seed_group::<OrTwo>(&db).await;
    seed_group::<OrThree>(&db).await;

    let matched = ids(
        OrOne::query()
            .where_eq("title", "a")
            .or_where_eq("title", "b"),
        &db,
    )
    .await;
    assert_eq!(matched, vec![1, 2]);

    let by_views = ids(
        OrOne::query()
            .where_op("views", Operator::Ge, 9)
            .or_where_op("views", Operator::Le, 1),
        &db,
    )
    .await;
    assert_eq!(by_views, vec![1, 3, 4]);

    let listed = ids(
        OrTwo::query().where_eq("title", "a").or_where_in("id", [4]),
        &db,
    )
    .await;
    assert_eq!(listed, vec![1, 4]);

    let nulls = ids(
        OrThree::query()
            .where_eq("title", "zzz")
            .or_where_null("views"),
        &db,
    )
    .await;
    assert_eq!(nulls, vec![5]);

    let not_nulls = ids(
        OrThree::query()
            .where_eq("title", "zzz")
            .or_where_not_null("views"),
        &db,
    )
    .await;
    assert_eq!(not_nulls, vec![1, 2, 3, 4]);

    teardown(&db, OrOne::TABLE).await;
    teardown(&db, OrTwo::TABLE).await;
    teardown(&db, OrThree::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn where_group_keeps_its_conditions_together() {
    let Some(db) = connect().await else { return };
    seed_group::<GroupOne>(&db).await;

    // (title = 'a' OR title = 'b') AND views >= 5. Without the group, row 1 would match too.
    let grouped = ids(
        GroupOne::query()
            .where_group(|q| q.where_eq("title", "a").or_where_eq("title", "b"))
            .where_op("views", Operator::Ge, 5),
        &db,
    )
    .await;
    assert_eq!(grouped, vec![2]);

    // id = 1 OR (title = 'c' AND views >= 5).
    let or_group = ids(
        GroupOne::query()
            .where_eq("id", 1)
            .or_where_group(|q| q.where_eq("title", "c").where_op("views", Operator::Ge, 5)),
        &db,
    )
    .await;
    assert_eq!(or_group, vec![1, 3]);

    // title = 'c' AND (views < 5 OR views = 9), with the inner group nested.
    let nested = ids(
        GroupOne::query().where_group(|q| {
            q.where_eq("title", "c")
                .where_group(|g| g.where_op("views", Operator::Lt, 5).or_where_eq("views", 9))
        }),
        &db,
    )
    .await;
    assert_eq!(nested, vec![3, 4]);

    let counted = GroupOne::query()
        .where_group(|q| q.where_eq("title", "a").or_where_eq("title", "b"))
        .count(&db)
        .await
        .expect("counts");
    assert_eq!(counted, 2);

    teardown(&db, GroupOne::TABLE).await;
    db.close().await;
}

#[tokio::test]
async fn an_empty_group_adds_nothing_and_group_errors_surface() {
    let Some(db) = connect().await else { return };
    seed_group::<GroupTwo>(&db).await;

    let all = GroupTwo::query()
        .where_group(|q| q)
        .count(&db)
        .await
        .expect("counts");
    assert_eq!(all, 5);

    let err = GroupTwo::query()
        .where_group(|q| q.where_eq("bad`column", 1))
        .count(&db)
        .await
        .expect_err("the group's bad column is reported");
    assert!(matches!(err, Error::InvalidIdentifier(ref name) if name == "bad`column"));

    teardown(&db, GroupTwo::TABLE).await;
    db.close().await;
}

/// A row of two columns, for a `select` that leaves out `views`.
#[derive(Debug, PartialEq)]
struct TitleOnly {
    id: i64,
    title: String,
}

impl<'r, R> FromRow<'r, R> for TitleOnly
where
    R: Row,
    &'r str: sqlx::ColumnIndex<R>,
    i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    fn from_row(row: &'r R) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            title: row.try_get("title")?,
        })
    }
}

#[tokio::test]
async fn get_as_and_first_as_decode_a_partial_select() {
    let Some(db) = connect().await else { return };
    setup(&db, Typed::TABLE).await;
    seed(
        &db,
        Typed::TABLE,
        &[
            row(1, "first", Some(10)),
            row(2, "second", None),
            row(3, "third", Some(30)),
        ],
    )
    .await;

    // A tuple of the selected columns, with the same clauses as get.
    let pairs = Query::<Typed>::table()
        .select(&["id", "title"])
        .order_by("id", Direction::Asc)
        .get_as::<(i64, String)>(&db)
        .await
        .expect("gets");
    assert_eq!(
        pairs,
        vec![
            (1, "first".to_owned()),
            (2, "second".to_owned()),
            (3, "third".to_owned())
        ]
    );

    // A struct with only the selected fields, with where, order, limit and offset.
    let page = Typed::query()
        .select(&["id", "title"])
        .where_op("id", Operator::Ge, 1)
        .order_by("id", Direction::Asc)
        .limit(2)
        .offset(1)
        .get_as::<TitleOnly>(&db)
        .await
        .expect("gets");
    assert_eq!(
        page,
        vec![
            TitleOnly {
                id: 2,
                title: "second".into()
            },
            TitleOnly {
                id: 3,
                title: "third".into()
            },
        ]
    );

    // first_as takes the first row in the order given, and None when nothing matches.
    let last = Query::<Typed>::table()
        .select(&["id", "title"])
        .order_by("id", Direction::Desc)
        .offset(1)
        .first_as::<(i64, String)>(&db)
        .await
        .expect("finds");
    assert_eq!(last, Some((2, "second".to_owned())));

    let missing = Query::<Typed>::table()
        .select(&["id", "title"])
        .where_eq("id", 99)
        .first_as::<TitleOnly>(&db)
        .await
        .expect("finds");
    assert_eq!(missing, None);

    // The lock applies to the typed calls too, inside a transaction.
    let locked = db
        .transaction(async |tx| {
            Query::<Typed>::table()
                .select(&["id", "title"])
                .where_eq("id", 3)
                .for_update()
                .first_as::<(i64, String)>(&mut *tx)
                .await
        })
        .await
        .expect("locks");
    assert_eq!(locked, Some((3, "third".to_owned())));

    teardown(&db, Typed::TABLE).await;
    db.close().await;
}

/// A row of a table whose primary key is text, such as a post type's key.
#[derive(Debug, PartialEq)]
struct TextKey {
    slug: String,
    title: String,
}

impl<'r, R> FromRow<'r, R> for TextKey
where
    R: Row,
    &'r str: sqlx::ColumnIndex<R>,
    String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    fn from_row(row: &'r R) -> Result<Self, sqlx::Error> {
        Ok(Self {
            slug: row.try_get("slug")?,
            title: row.try_get("title")?,
        })
    }
}

impl Model for TextKey {
    const TABLE: &'static str = "orbit_query_text_key";
    const PRIMARY_KEY: &'static str = "slug";
    const FILLABLE: &'static [&'static str] = &["slug", "title"];
}

#[tokio::test]
async fn insert_with_a_text_primary_key() {
    let Some(db) = connect().await else { return };
    common::drop_tables(&db, &[TextKey::TABLE]).await;
    common::exec(
        &db,
        "CREATE TABLE `orbit_query_text_key` (
            slug VARCHAR(64) NOT NULL PRIMARY KEY,
            title VARCHAR(255) NOT NULL
        )",
    )
    .await;

    let id = TextKey::query()
        .insert(&db, &[("slug", "page".into()), ("title", "Pages".into())])
        .await
        .expect("inserts a row with a text key");
    // No id is generated for a text key. MySQL and PostgreSQL report 0; SQLite reports the
    // rowid, which every SQLite table has.
    let expected = if common::on_sqlite(db.driver()) { 1 } else { 0 };
    assert_eq!(id, expected);

    let saved = TextKey::query().find(&db, "page").await.expect("finds");
    assert_eq!(
        saved,
        Some(TextKey {
            slug: "page".into(),
            title: "Pages".into(),
        })
    );

    common::drop_tables(&db, &[TextKey::TABLE]).await;
    db.close().await;
}

model!(InsertInt, "orbit_query_insert_int");

#[tokio::test]
async fn insert_returns_the_id_of_a_32_bit_key() {
    let Some(db) = connect().await else { return };
    let table = InsertInt::TABLE;
    common::drop_tables(&db, &[table]).await;
    let key = if common::on_postgres(db.driver()) {
        "SERIAL PRIMARY KEY"
    } else if common::on_sqlite(db.driver()) {
        "INTEGER PRIMARY KEY AUTOINCREMENT"
    } else {
        "INT AUTO_INCREMENT PRIMARY KEY"
    };
    common::exec(
        &db,
        &format!(
            "CREATE TABLE `{table}` (id {key}, title VARCHAR(255) NOT NULL, views BIGINT NULL)"
        ),
    )
    .await;

    let first = InsertInt::query()
        .insert(&db, &[("title", "a".into())])
        .await
        .expect("inserts");
    let second = InsertInt::query()
        .insert(&db, &[("title", "b".into())])
        .await
        .expect("inserts");
    assert_eq!((first, second), (1, 2));

    common::drop_tables(&db, &[table]).await;
    db.close().await;
}

model!(LikeCase, "orbit_query_like");

#[tokio::test]
async fn like_ignores_case_and_keeps_its_wildcards() {
    let Some(db) = connect().await else { return };
    setup(&db, LikeCase::TABLE).await;
    seed(
        &db,
        LikeCase::TABLE,
        &[
            row(1, "Hello World", Some(1)),
            row(2, "HELLO again", Some(2)),
            row(3, "goodbye", Some(3)),
            row(4, "a_b", Some(4)),
            row(5, "axb", Some(5)),
        ],
    )
    .await;

    // Case-insensitive on every database, as Laravel's whereLike is by default.
    let hello = ids(
        LikeCase::query().where_op("title", Operator::Like, "hello%"),
        &db,
    )
    .await;
    assert_eq!(hello, vec![1, 2]);

    let world = ids(
        LikeCase::query()
            .where_op("title", Operator::Like, "%WORLD")
            .or_where_op("title", Operator::Like, "GOOD%"),
        &db,
    )
    .await;
    assert_eq!(world, vec![1, 3]);

    // The value is the pattern: `_` matches any one character, as in Laravel.
    let underscore = ids(
        LikeCase::query().where_op("title", Operator::Like, "a_b"),
        &db,
    )
    .await;
    assert_eq!(underscore, vec![4, 5]);

    // A non-text column is compared as text on PostgreSQL, as Laravel casts it there.
    let views = ids(
        LikeCase::query().where_op("views", Operator::Like, "3"),
        &db,
    )
    .await;
    assert_eq!(views, vec![3]);

    teardown(&db, LikeCase::TABLE).await;
    db.close().await;
}
