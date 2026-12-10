//! Prints a run as Markdown, as `BENCHMARKS.md` holds it: what the run measured, from
//! `run.json`, then `results.jsonl` as one table per workload, with a column per engine. When a
//! measurement was taken more than once, the latest counts.
//!
//! Every result names the Lexicon commit it measured, and the report refuses results from a
//! commit other than the run's, so a table never mixes two versions of Lexicon.

use std::collections::BTreeMap;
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

    stamp(&run);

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
            "\n## {} workload, {} rows\n",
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

/// The title, and what the run measured: the Lexicon commit, the machine, and each engine's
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

    println!("# Lexicon benchmarks\n");
    println!(
        "These results compare Lexicon with Meilisearch and Typesense on the same workloads, \
         through `laravel::search`, on one machine. `bench/run.sh` produced them, and \
         [bench/README.md](bench/README.md) describes what each row measures and how to run the \
         suite. Compare results only within this file: another machine or commit gives other \
         numbers.\n"
    );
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
