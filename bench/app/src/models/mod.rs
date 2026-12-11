use laravel::model::model;
use laravel::search::Searchable;

/// A generated document, marked as an application would mark a blog post.
#[model(searchable(embedding(dimensions = 64)))]
pub struct Document {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search]
    pub body: String,
    #[search(text, filterable)]
    pub category: String,
    #[search(filterable, sortable)]
    pub views: i64,
    #[search(filterable)]
    pub published: bool,
}

impl Searchable for Document {
    fn embedding_input(&self) -> Option<String> {
        Some(self.title.clone())
    }
}
