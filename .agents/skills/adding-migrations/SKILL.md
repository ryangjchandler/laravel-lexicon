---
name: adding-migrations
description: Adds database migrations to this Laravel Rust package and tests them. Use when asked to add or change a database table, column, or index the package owns.
---

# Adding migrations

The package's migrations are files in `database/migrations/`. `laravel::db::migrations!` in `src/provider.rs` embeds them at compile time, `build.rs` makes Cargo recompile when one is added, and applications run them together with their own migrations, in filename order, when they run `laravel migrate`.

1. Create `database/migrations/<YYYY_MM_DD_HHMMSS>_<description>.rs`, using the current UTC time, such as `2026_11_02_090000_create_skeleton_invoices_table.rs`. Packages have no `make:migration` command. Prefix every table with `skeleton_`, because the package's tables share the application's database.
2. Each file defines one `migrate` function:

```rust
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("skeleton_invoices", |table| {
            table.id();
            table.string("number").unique();
            table.timestamps();
        })
        .await
}
```

Use the schema builder rather than raw SQL: applications may run PostgreSQL, MySQL, MariaDB, or SQLite, and the builder works on all four. When raw SQL is unavoidable, branch on `tx.driver()`. The framework's `schema.md` lists column types and indexes.

3. Migrations are forward-only, and an application records each one by filename. Never edit or rename a migration that has been released; change a released table with a new migration.
4. Tests run the migrations on in-memory SQLite: `configure()` in `tests/package.rs` sets `DATABASE_URL` and calls `refresh_database()`, and each test runs in a transaction that is rolled back. Assert on tables with `app.assert_database_has(table, json!({..}))`, `assert_database_count`, `assert_database_missing`, and `assert_database_empty`.

Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
