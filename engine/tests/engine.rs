//! The engine without Laravel: two engines that share an in-memory storage, as two processes
//! share a bucket.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use lexicon_engine::{
    BoxFuture, Chunks, Document, Field, Highlighter, Host, Index, Lexicon, Operator, Options,
    Query, Ranking, Result, Storage,
};
use serde_json::{Value as Json, json};

#[derive(Clone, Default)]
struct Memory(Arc<Mutex<BTreeMap<String, Bytes>>>);

impl Memory {
    fn list(&self, dir: &str, directories: bool) -> Vec<String> {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        let mut found: Vec<String> = self
            .0
            .lock()
            .unwrap()
            .keys()
            .filter_map(|path| {
                let rest = path.strip_prefix(&prefix)?;
                match (rest.split_once('/'), directories) {
                    (Some((child, _)), true) => Some(format!("{prefix}{child}")),
                    (None, false) => Some(path.clone()),
                    _ => None,
                }
            })
            .collect();
        found.dedup();
        found
    }
}

impl Storage for Memory {
    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Bytes>>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().get(path).cloned()) })
    }

    fn put<'a>(&'a self, path: &'a str, contents: Bytes) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(path.to_owned(), contents);
            Ok(())
        })
    }

    fn put_chunks<'a>(&'a self, path: &'a str, chunks: Chunks) -> BoxFuture<'a, Result<()>> {
        let contents: Vec<u8> = chunks.flat_map(|chunk| chunk.to_vec()).collect();
        self.put(path, Bytes::from(contents))
    }

    fn files<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move { Ok(self.list(dir, false)) })
    }

    fn directories<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move { Ok(self.list(dir, true)) })
    }

    fn size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(path)
                .map_or(0, |bytes| bytes.len() as u64))
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().remove(path);
            Ok(())
        })
    }

    fn delete_directory<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let prefix = format!("{dir}/");
            let mut files = self.0.lock().unwrap();
            let before = files.len();
            files.retain(|path, _| !path.starts_with(&prefix));
            Ok(files.len() != before)
        })
    }
}

#[derive(Clone, Default)]
struct Tokio(Arc<Mutex<HashSet<String>>>);

impl Host for Tokio {
    fn locked<'a>(
        &'a self,
        name: &'a str,
        _ttl: Duration,
        work: BoxFuture<'a, Result<()>>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            if !self.0.lock().unwrap().insert(name.to_owned()) {
                return Ok(false);
            }
            let ran = work.await;
            self.0.lock().unwrap().remove(name);
            ran.map(|()| true)
        })
    }

    fn background(&self, work: BoxFuture<'static, Result<()>>) -> Result<()> {
        tokio::spawn(work);
        Ok(())
    }
}

fn index() -> Index {
    let field = |name: &'static str, text: bool, weight: u32, filter: bool| Field {
        name: name.into(),
        text,
        weight,
        filter,
        sort: filter,
    };
    Index {
        name: "posts".to_owned(),
        model: "Post".into(),
        key: "id".into(),
        fields: vec![
            field("title", true, 3, false),
            field("body", true, 1, false),
            field("views", false, 1, true),
        ],
        dimensions: None,
    }
}

fn post(id: i64, title: &str, body: &str, views: i64) -> Document {
    let Json::Object(fields) = json!({ "title": title, "body": body, "views": views }) else {
        unreachable!()
    };
    Document {
        key: json!(id),
        fields,
        embedding: None,
    }
}

fn query(terms: &str) -> Query<'_> {
    Query {
        terms,
        ranking: Ranking::Text,
        filters: Vec::new(),
        sort: Vec::new(),
        offset: 0,
        limit: None,
        facets: Vec::new(),
        facet_limit: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn engines_share_indexes_through_their_storage() -> Result<()> {
    let storage = Memory::default();
    let host = Tokio::default();
    let options = Options {
        compact_after: 3,
        ..Options::default()
    };
    let writer = Arc::new(Lexicon::new(options.clone(), storage.clone(), host.clone()));
    let reader = Arc::new(Lexicon::new(options, storage.clone(), host));
    let index = index();

    // The reader loads the empty index before the writes, so it sees them only on a refresh...
    assert_eq!(reader.search(&index, &query("rust")).await?.total, 0);
    writer
        .upsert(
            &index,
            vec![
                post(1, "Rust storage", "segments", 10),
                post(2, "Pasta", "a rust coloured sauce", 50),
                post(3, "Laravel", "queues", 30),
            ],
        )
        .await?;
    writer
        .upsert(&index, vec![post(4, "Rust", "again", 5)])
        .await?;
    writer.delete(&index, vec![json!(4)]).await?;
    reader.refresh().await?;

    // ...where a title match outranks a body match, and a filter applies to the terms' matches.
    let found = reader.search(&index, &query("rust")).await?;
    assert_eq!(found.keys, [json!(1), json!(2)]);
    let value = json!(20);
    let popular = Query {
        filters: vec![lexicon_engine::Filter {
            field: "views",
            operator: Operator::Gt,
            value: &value,
        }],
        ..query("rust")
    };
    assert_eq!(reader.search(&index, &popular).await?.keys, [json!(2)]);

    // Three writes compact into a segment and a manifest, which a new engine loads...
    writer.refresh().await?;
    let files = storage.list("lexicon/posts/segments", false);
    assert!(files.iter().any(|file| file.ends_with(".idx")), "{files:?}");
    assert!(!storage.list("lexicon/posts/manifest", false).is_empty());
    let fresh = Lexicon::new(Options::default(), storage.clone(), Tokio::default());
    assert_eq!(
        fresh.search(&index, &query("rust")).await?.keys,
        [json!(1), json!(2)]
    );
    assert_eq!(fresh.search(&index, &query("")).await?.total, 3);

    assert!(writer.delete_index("posts").await?);
    assert!(storage.0.lock().unwrap().is_empty());

    Ok(())
}

#[test]
fn highlights_mark_the_words_a_search_matches() {
    let mark =
        |terms: &str, text: &str| Highlighter::new(terms, &["tags"]).highlight(text, "[", "]");

    // Typos by length, never in the first letter, and a prefix only for the last word...
    assert_eq!(mark("carbonnara", "Carbonara night"), "[Carbonara] night");
    assert_eq!(mark("ramne broth", "Ramen broth"), "[Ramen] [broth]");
    assert_eq!(mark("pho", "Pho or phi"), "[Pho] or phi");
    assert_eq!(mark("xarbonara", "carbonara"), "carbonara");
    assert_eq!(
        mark("carbonara gua", "guanciale carbonara"),
        "[guanciale] [carbonara]"
    );
    assert_eq!(
        mark("gua carbonara", "guanciale carbonara"),
        "guanciale [carbonara]"
    );

    // ...quoted words only as spelled, in order...
    assert_eq!(
        mark(
            r#""point in time" backups"#,
            "Point in time backups, in time"
        ),
        "[Point] [in] [time] [backups], in time"
    );
    assert_eq!(mark(r#""poin""#, "point"), "point");

    // ...without the filters typed among the terms, and escaped for HTML.
    assert_eq!(
        mark("backups tags:database", "database backups"),
        "database [backups]"
    );
    assert_eq!(
        Highlighter::new("backups tags:database", &[]).highlight("database backups", "[", "]"),
        "[database] [backups]"
    );
    assert_eq!(
        mark("pasta", "<b>Pasta</b> & co"),
        "&lt;b&gt;[Pasta]&lt;/b&gt; &amp; co"
    );
    assert_eq!(mark("crème", "Crème brûlée"), "[Crème] brûlée");

    // A snippet keeps the window with the most distinct matches.
    let text = "one two three four five rust six pasta seven eight nine ten";
    let highlighter = Highlighter::new("rust pasta", &[]);
    assert_eq!(
        highlighter.snippet(text, 4, "[", "]"),
        "…five [rust] six [pasta]…"
    );
    assert_eq!(
        highlighter.snippet("no match here at all", 3, "[", "]"),
        "no match here…"
    );
    assert_eq!(highlighter.snippet("rust here", 5, "[", "]"), "[rust] here");
}

/// The highlighter marks a word exactly when a search of the same terms finds it, so the two
/// can't drift apart.
#[tokio::test(flavor = "multi_thread")]
async fn highlights_agree_with_searches() -> Result<()> {
    let lexicon = Arc::new(Lexicon::new(
        Options::default(),
        Memory::default(),
        Tokio::default(),
    ));
    let index = index();
    let words = [
        "carbonara",
        "carbonera",
        "carbonaras",
        "acrbonara",
        "ramen",
        "raemn",
        "ramens",
        "pho",
        "phos",
        "phi",
        "guanciale",
        "guancia",
        "spaghetti",
        "spagetti",
        "spahgetti",
        "lasagne",
    ];
    let documents = words
        .iter()
        .enumerate()
        .map(|(id, word)| post(id as i64, word, "", 0))
        .collect();
    lexicon.upsert(&index, documents).await?;

    for terms in [
        "carbonara",
        "ramen",
        "raemn",
        "pho",
        "guan",
        "spaghetti",
        "spagheti",
        "lasagna",
        "carbon",
    ] {
        let found: HashSet<i64> = lexicon
            .search(&index, &query(terms))
            .await?
            .keys
            .iter()
            .filter_map(Json::as_i64)
            .collect();
        let highlighter = Highlighter::new(terms, &[]);
        let marked: HashSet<i64> = words
            .iter()
            .enumerate()
            .filter(|(_, word)| !highlighter.matches(word).is_empty())
            .map(|(id, _)| id as i64)
            .collect();
        assert_eq!(found, marked, "`{terms}`");
    }
    Ok(())
}
