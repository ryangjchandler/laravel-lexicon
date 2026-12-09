use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("skeleton_greetings", |table| {
            table.id();
            table.string("message");
            table.timestamps();
        })
        .await
}
