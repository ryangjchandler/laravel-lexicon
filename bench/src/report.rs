//! Prints a run as Markdown, as `BENCHMARKS.md` holds it: an overview of the numbers that matter
//! most, what the run measured, from `run.json`, then `results.jsonl` as one table per workload,
//! with a column per engine. When a
//! measurement was taken more than once, the latest counts.
//!
//! Every result names the Lexicon commit it measured, and the report refuses results from a
//! commit other than the run's, so a table never mixes two versions of Lexicon.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value as Json;

#[derive(Deserialize)]
struct Line {
    commit: Option<String>,
    engine: String,
    workload: String,
    rows: usize,
    metric: String,
    value: f64,
    unit: String,
}

/// A table's metrics with their units, its engines, and each metric's value by engine.
type Table = (
    Vec<(String, String)>,
    Vec<String>,
    BTreeMap<(String, String), f64>,
);

pub fn print(work: &Path) -> laravel::Result<()> {
    let run: Json = std::fs::read(work.join("run.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| {
            laravel::Error::msg(format!(
                "{} has no run.json; bench/run.sh writes it",
                work.display()
            ))
        })?;
    let commit = run["lexicon"]["commit"].as_str().unwrap_or_default();
    let text = std::fs::read_to_string(work.join("results.jsonl")).unwrap_or_default();
    let lines: Vec<Line> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if let Some(line) = lines
        .iter()
        .find(|line| line.commit.as_deref() != Some(commit))
    {
        return Err(laravel::Error::msg(format!(
            "`{}` measured Lexicon {}, but this run measures {commit}; start a new run rather than \
             mix commits",
            line.engine,
            line.commit.as_deref().unwrap_or("at an unknown commit"),
        )));
    }

    println!("# Lexicon benchmarks\n");
    println!(
        "These results compare Lexicon with Meilisearch and Typesense on the same workloads, \
         through `laravel::search`, on one machine. `bench/run.sh` produced them, and \
         [bench/README.md](bench/README.md) describes what each row measures and how to run the \
         suite. Compare results only within this file: another machine or commit gives other \
         numbers.\n"
    );
    overview(&run, &lines);
    stamp(&run);
    println!("\n## Full results");

    // Workload and rows, then metrics in the order they were first measured...
    let mut tables: BTreeMap<(String, usize), Table> = BTreeMap::new();
    for line in lines {
        let (metrics, engines, values) = tables.entry((line.workload, line.rows)).or_default();
        if !metrics.iter().any(|(metric, _)| *metric == line.metric) {
            metrics.push((line.metric.clone(), line.unit));
        }
        if !engines.contains(&line.engine) {
            engines.push(line.engine.clone());
        }
        values.insert((line.metric, line.engine), line.value);
    }

    for ((workload, rows), (metrics, engines, values)) in tables {
        println!(
            "\n### {} workload, {} rows\n",
            capitalize(&workload),
            thousands(rows)
        );
        println!("| Metric | {} |", engines.join(" | "));
        println!("| --- |{}", " ---: |".repeat(engines.len()));
        for (metric, unit) in metrics {
            let cells: Vec<String> = engines
                .iter()
                .map(|engine| {
                    values.get(&(metric.clone(), engine.clone())).map_or_else(
                        || "–".to_owned(),
                        |value| format!("{value:.2} {unit}").trim().to_owned(),
                    )
                })
                .collect();
            println!("| {metric} | {} |", cells.join(" | "));
        }
    }

    Ok(())
}

/// What the run measured: the Lexicon commit, the machine, and each engine's
/// version and limits.
fn stamp(run: &Json) {
    let text = |value: &Json| value.as_str().unwrap_or("unknown").to_owned();
    let lexicon = &run["lexicon"];
    let stamped = text(&lexicon["commit"]);
    let (commit, dirty) = match stamped.strip_suffix("-dirty") {
        Some(commit) => (commit, " with uncommitted changes"),
        None => (stamped.as_str(), ""),
    };
    let short = commit.get(..7).unwrap_or(commit);
    let commit = match run["repository"].as_str() {
        Some(repository) => {
            format!("[`{short}`](https://github.com/{repository}/commit/{commit}){dirty}")
        }
        None => format!("`{short}`{dirty}"),
    };
    let machine = &run["machine"];

    println!("\n## How these were measured\n");
    println!(
        "- **Lexicon:** {} at commit {commit}",
        text(&lexicon["version"])
    );
    println!("- **Run:** {}", text(&run["started"]));
    println!(
        "- **Machine:** {}; {}, {} CPUs, {} MiB of memory; {}, kernel {}",
        text(&machine["host"]),
        text(&machine["cpu"]),
        machine["cpus"],
        machine["memory_mib"],
        text(&machine["os"]),
        text(&machine["kernel"]),
    );
    println!(
        "- **Tools:** {}; Docker {}",
        text(&machine["rustc"]),
        text(&machine["docker"])
    );
    println!(
        "- **Data:** {} documents and {} queries from Qdrant's DBpedia dataset with OpenAI \
         `text-embedding-3-small` embeddings",
        thousands(run["rows"].as_u64().unwrap_or_default() as usize),
        run["queries"],
    );

    println!("\n| Column | Engine | Application | Engine server | Imports | Import timeout |");
    println!("| --- | --- | --- | --- | --- | --- |");
    if let Some(engines) = run["engines"].as_object() {
        for (label, engine) in engines {
            let image = engine["image"]
                .as_str()
                .map_or_else(String::new, |image| format!(" (`{image}`)"));
            println!(
                "| {label} | {} {}{image} | {} | {} | {} | {} s |",
                text(&engine["engine"]),
                text(&engine["version"]),
                text(&engine["app"]),
                engine["server"]
                    .as_str()
                    .unwrap_or("inside the application"),
                text(&engine["imports"]),
                engine["timeout"],
            );
        }
    }
}

/// The overview table: the handful of numbers that matter most, one column per engine. A number
/// the run couldn't produce shows why, such as `OOM at 512 MiB`.
fn overview(run: &Json, lines: &[Line]) {
    let mut values: HashMap<(&str, &str, &str), f64> = HashMap::new();
    let mut engines: Vec<&str> = Vec::new();
    for line in lines {
        values.insert((&line.workload, &line.metric, &line.engine), line.value);
        if !engines.contains(&line.engine.as_str()) {
            engines.push(&line.engine);
        }
    }
    let get = |workload: &str, metric: &str, engine: &str| -> Option<f64> {
        values.get(&(workload, metric, engine)).copied()
    };
    // The memory limit in a column's `1 CPU, 512M`, as `512 MiB`...
    let limit = |engine: &str, field: &str| -> String {
        let limit = run["engines"][engine][field].as_str().unwrap_or_default();
        let limit = limit.rsplit(", ").next().unwrap_or(limit);
        match limit.strip_suffix('G') {
            Some(size) => format!("{size} GiB"),
            None => format!("{} MiB", limit.trim_end_matches('M')),
        }
    };
    let rows = run["rows"].as_u64().unwrap_or_default();
    // Why a workload's import in `mode` produced nothing, or `None` when it didn't run...
    let failure = |workload: &str, engine: &str, mode: &str| -> Option<String> {
        if get(
            workload,
            &format!("engine OOM-killed during import ({mode})"),
            engine,
        )
        .is_some()
        {
            return Some(format!("OOM at {}", limit(engine, "server")));
        }
        if let Some(indexed) = get(
            workload,
            &format!("import ({mode}): rows indexed by the timeout"),
            engine,
        ) {
            let minutes = get(
                workload,
                &format!("import ({mode}): timed out after"),
                engine,
            )
            .unwrap_or_default()
                / 60.0;
            return Some(format!(
                "timed out at {} rows after {minutes:.0} min",
                thousands(indexed as usize),
            ));
        }
        if get(
            workload,
            &format!("import ({mode}): timed out after"),
            engine,
        )
        .is_some()
        {
            return Some("timed out".to_owned());
        }
        match get(
            workload,
            &format!("import ({mode}) failed with exit code"),
            engine,
        ) {
            // The application's cgroup kills it with SIGKILL when it runs out of memory...
            Some(137.0) => Some(format!("OOM at {}", limit(engine, "app"))),
            Some(_) => Some("failed".to_owned()),
            None => get(workload, "search failed with exit code", engine)
                .map(|_| "search failed".to_owned()),
        }
    };
    // The import mode that searches follow: the last one the column ran...
    let last = |engine: &str| -> String {
        run["engines"][engine]["imports"]
            .as_str()
            .and_then(|imports| imports.split_whitespace().last())
            .unwrap_or("sync")
            .to_owned()
    };
    let cell = |value: Option<f64>,
                workload: &str,
                engine: &str,
                mode: &str,
                format: &dyn Fn(f64) -> String| {
        value.map_or_else(
            || failure(workload, engine, mode).unwrap_or_else(|| "not run".to_owned()),
            format,
        )
    };
    // The application's memory plus, for an external engine, its server's...
    let memory = |workload: &str, app: &str, server: &str, engine: &str| -> Option<f64> {
        let app = get(workload, app, engine)?;
        if run["engines"][engine]["server"].is_null() {
            return Some(app);
        }
        Some(app + get(workload, server, engine)?)
    };
    let per_second = |value: f64| format!("{} rows/s", thousands(value.round() as usize));
    let ms = |value: f64| {
        if value < 10.0 {
            format!("{value:.2} ms")
        } else {
            format!("{value:.1} ms")
        }
    };
    let mib = |value: f64| format!("{value:.0} MiB");
    let percent = |value: f64| format!("{value:.1}%");
    let seconds = |value: f64| format!("{:.2} s", value / 1000.0);

    let servers: Vec<String> = engines
        .iter()
        .filter(|engine| !run["engines"][**engine]["server"].is_null())
        .map(|engine| limit(engine, "server"))
        .collect();
    let apps: Vec<String> = engines.iter().map(|engine| limit(engine, "app")).collect();
    println!("## Overview\n");
    print!(
        "{} documents. The application runs on 1 CPU with {}, which Lexicon shares",
        thousands(rows as usize),
        apps.first().cloned().unwrap_or_default()
    );
    match servers.first() {
        Some(server) => println!(
            ", and each external engine runs in its own container with 1 CPU and {server}. \
             Their memory below is the application's plus the engine's."
        ),
        None => println!("."),
    }
    if apps
        .iter()
        .chain(&servers)
        .any(|size| Some(size) != apps.first())
    {
        println!(
            "Some columns use other limits, which the table under \"How these were measured\" lists."
        );
    }
    let names: Vec<String> = engines.iter().map(|engine| capitalize(engine)).collect();
    println!("\n| | {} |", names.join(" | "));
    println!("| --- |{}", " ---: |".repeat(engines.len()));

    // An import that ran out of memory after it finished records its throughput too, so the
    // failure comes first...
    let import = |workload: &str, mode: &str, engine: &str| {
        failure(workload, engine, mode).unwrap_or_else(|| {
            let metric = format!("import ({mode}): throughput");
            cell(
                get(workload, &metric, engine),
                workload,
                engine,
                mode,
                &per_second,
            )
        })
    };
    type Row<'a> = (&'a str, Box<dyn Fn(&str) -> String + 'a>);
    let rows_out: Vec<Row> = vec![
        (
            "Import, text (sync)",
            Box::new(|engine: &str| import("text", "sync", engine)),
        ),
        (
            "Import, semantic (sync)",
            Box::new(|engine: &str| import("semantic", "sync", engine)),
        ),
        (
            "Import, semantic (queued)",
            Box::new(|engine: &str| import("semantic", "queued", engine)),
        ),
        (
            "Word search, p50",
            Box::new(|engine: &str| {
                cell(
                    get("text", "word: p50", engine),
                    "text",
                    engine,
                    &last(engine),
                    &ms,
                )
            }),
        ),
        (
            "Filtered and sorted search, p50",
            Box::new(|engine: &str| {
                cell(
                    get("text", "prefix + filter + sort: p50", engine),
                    "text",
                    engine,
                    &last(engine),
                    &ms,
                )
            }),
        ),
        (
            "Semantic search, p50",
            Box::new(|engine: &str| {
                cell(
                    get("semantic", "semantic: p50", engine),
                    "semantic",
                    engine,
                    &last(engine),
                    &ms,
                )
            }),
        ),
        (
            "Hybrid search, p50",
            Box::new(|engine: &str| {
                cell(
                    get("semantic", "hybrid: p50", engine),
                    "semantic",
                    engine,
                    &last(engine),
                    &ms,
                )
            }),
        ),
        (
            "Semantic recall@10",
            Box::new(|engine: &str| {
                cell(
                    get("semantic", "semantic: recall@10", engine),
                    "semantic",
                    engine,
                    &last(engine),
                    &percent,
                )
            }),
        ),
        (
            "Memory after searches, text",
            Box::new(|engine: &str| {
                let value = memory(
                    "text",
                    "app RSS after searches",
                    "engine RSS after searches",
                    engine,
                );
                cell(value, "text", engine, &last(engine), &mib)
            }),
        ),
        (
            "Memory after searches, semantic",
            Box::new(|engine: &str| {
                let value = memory(
                    "semantic",
                    "app RSS after searches",
                    "engine RSS after searches",
                    engine,
                );
                cell(value, "semantic", engine, &last(engine), &mib)
            }),
        ),
        // A timed-out import records its memory too, so its failure comes first...
        (
            "Peak memory, semantic import (sync)",
            Box::new(|engine: &str| {
                failure("semantic", engine, "sync").unwrap_or_else(|| {
                    let value = memory(
                        "semantic",
                        "app peak RSS after import (sync)",
                        "engine peak RSS after import (sync)",
                        engine,
                    );
                    cell(value, "semantic", engine, "sync", &mib)
                })
            }),
        ),
        (
            "Cold start to first result",
            Box::new(|engine: &str| {
                cell(
                    get("text", "cold: engine start to first result", engine),
                    "text",
                    engine,
                    &last(engine),
                    &seconds,
                )
            }),
        ),
    ];
    for (name, row) in &rows_out {
        let cells: Vec<String> = engines.iter().map(|engine| row(engine)).collect();
        println!("| {name} | {} |", cells.join(" | "));
    }
    println!(
        "\nLower is better except for import throughput and recall. Memory is resident memory \
         (RSS). Cold start runs from starting the engine, or the application for Lexicon, to the \
         first search result."
    );
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
