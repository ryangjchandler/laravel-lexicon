use laravel::search::{Index, Searchable};
use lexicon_engine::Highlighter;

/// A highlighter for a search of `M` with `terms`, which marks the words the search matched in
/// text the application already has, such as the models `get` or `paginate` loaded. It leaves
/// out the filters typed among the terms on `M`'s fields, such as `tags:database`.
///
/// ```ignore
/// let highlighter = laravel_lexicon::highlighter::<Post>(&terms);
/// for post in Post::search(&terms).get().await? {
///     let title = highlighter.highlight(&post.title, "<mark>", "</mark>");
///     let excerpt = highlighter.snippet(&post.body, 20, "<mark>", "</mark>");
/// }
/// ```
#[must_use]
pub fn highlighter<M: Searchable>(terms: &str) -> Highlighter {
    let index = Index::of::<M>();
    let fields: Vec<&str> = index
        .fields
        .iter()
        .filter(|field| field.text.is_some() || field.filter || field.sort)
        .map(|field| field.name)
        .collect();
    Highlighter::new(terms, &fields)
}
