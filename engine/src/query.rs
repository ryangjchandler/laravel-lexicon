//! What the engine indexes and searches: an index's fields, its documents, and a search of it.

use std::borrow::Cow;

use serde_json::{Map, Value as Json};

/// An index, as the program's code declares it. Every process that shares an index should declare
/// it the same; one that declares other fields builds the index's segments again for its own.
#[derive(Debug, Clone)]
pub struct Index {
    /// The index's name, which names its directory on the storage.
    pub name: String,
    /// What the index holds, such as a model's name, for error messages.
    pub model: Cow<'static, str>,
    /// The name of the documents' key, which a filter or sort may name.
    pub key: Cow<'static, str>,
    pub fields: Vec<Field>,
    /// The dimensions of the documents' embeddings, if they have any.
    pub dimensions: Option<u32>,
}

/// A field of an index's documents.
#[derive(Debug, Clone)]
pub struct Field {
    pub name: Cow<'static, str>,
    /// Whether a search matches the field's words.
    pub text: bool,
    /// How much a match in the field counts against matches in the other text fields; at least 1.
    pub weight: u32,
    /// Whether a search may filter by the field.
    pub filter: bool,
    /// Whether a search may order by the field.
    pub sort: bool,
}

/// A document to store, which replaces any document with the same key.
#[derive(Debug, Clone)]
pub struct Document {
    pub key: Json,
    pub fields: Map<String, Json>,
    /// The document's embedding, for an index with dimensions.
    pub embedding: Option<Vec<f32>>,
}

/// A search of an index.
#[derive(Debug, Clone)]
pub struct Query<'a> {
    /// What a user typed, which may hold quoted phrases and filters such as `tag:database`.
    pub terms: &'a str,
    pub ranking: Ranking<'a>,
    /// Every filter a document must pass.
    pub filters: Vec<Filter<'a>>,
    /// The fields to order by, before the ranking's score.
    pub sort: Vec<Sort<'a>>,
    pub offset: u64,
    /// At most how many documents to return, or 1,000.
    pub limit: Option<u64>,
    /// The fields to count values of across every match, for `raw`'s `facets`. A field that a
    /// search filters by counts its whole values; a field it only matches as text counts its words.
    pub facets: Vec<&'a str>,
    /// At most how many values to count of each facet, the most common first, or 10.
    pub facet_limit: Option<u64>,
}

/// How a search orders the documents that match.
#[derive(Debug, Clone)]
pub enum Ranking<'a> {
    /// By how well their text matches the terms.
    Text,
    /// By how close their embeddings are to `vector`, the terms' embedding.
    Semantic {
        vector: Option<&'a [f32]>,
        min_similarity: Option<f64>,
    },
    /// By both, fused by weighted reciprocal rank.
    Hybrid {
        vector: Option<&'a [f32]>,
        min_similarity: Option<f64>,
        text_weight: f64,
        semantic_weight: f64,
    },
}

/// A condition on a field's value.
#[derive(Debug, Clone)]
pub struct Filter<'a> {
    pub field: &'a str,
    pub operator: Operator,
    pub value: &'a Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// The value is an array that holds the field's value.
    In,
    /// The value isn't an array that holds the field's value.
    NotIn,
}

/// A field to order by.
#[derive(Debug, Clone)]
pub struct Sort<'a> {
    pub field: &'a str,
    pub descending: bool,
}

/// What a search found.
#[derive(Debug, Clone)]
pub struct Results {
    /// The keys of the page of documents, in order.
    pub keys: Vec<Json>,
    /// How many documents match.
    pub total: u64,
    /// Each hit's key and score, and the total.
    pub raw: Json,
}
