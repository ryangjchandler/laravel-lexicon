# Lexicon engine

The search engine behind [Lexicon for Laravel Rust](https://github.com/ryangjchandler/laravel-lexicon): full-text and semantic indexes kept in memory and stored on object storage, with no server to run.

A program holds one `Lexicon`, gives it a `Storage`, such as an S3 bucket, and a `Host` that provides a shared lock and background tasks. Every process that shares the storage shares the indexes: each writes its changes as small log files, reads the others' on `refresh`, and compacts the log into immutable segments.

Most applications want an adapter rather than this crate. `laravel-lexicon` is the one for Laravel Rust.
