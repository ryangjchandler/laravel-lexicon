use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("documents", |table| {
            table.id();
            table.string("title");
            table.text("body");
            table.string("category");
            table.big_integer("views");
            table.boolean("published");
        })
        .await
}
