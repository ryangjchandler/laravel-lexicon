use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("bookmarks", |table| {
            table.id();
            table.string("title");
            table.string("tags");
            table.string("owner");
        })
        .await
}
