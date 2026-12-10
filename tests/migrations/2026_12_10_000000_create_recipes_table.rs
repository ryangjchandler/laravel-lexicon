use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("recipes", |table| {
            table.id();
            table.string("title");
            table.text("body");
            table.boolean("published");
        })
        .await
}
