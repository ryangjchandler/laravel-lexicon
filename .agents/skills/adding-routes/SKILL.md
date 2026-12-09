---
name: adding-routes
description: Adds HTTP routes and handlers to this Laravel Rust package, with tests. Use when asked to add an endpoint, page, route, handler, or API to the package.
---

# Adding routes

1. Write the handler as a `pub async fn` in `src/http/handlers/<resource>.rs`, one module per resource, and declare the module `pub` in `src/http/handlers/mod.rs`. Handler arguments are extractors: `Section<SkeletonConfig>` for configuration, `Inject<T>` for a service, `Params<T>` for route parameters, `Query<T>` for the query string, `Valid<T>` for validated input, and `Request`. The framework's `handlers.md` lists them all.
2. Register the route in a route file. Routes that browsers use go in `src/routes/web.rs` (sessions, cookies, CSRF). Stateless API routes go in a new `src/routes/api.rs` with the same `pub fn routes(route: &mut Router)` shape, declared in `src/routes/mod.rs` and registered in `src/provider.rs` with `app.routing().api(routes::api::routes);`. Laravel prefixes API routes with `/api`.
3. Start every URI with `/skeleton` so it can't collide with the application's routes or another package's.
4. Add a test to `tests/package.rs` that requests the route and asserts on the response:

```rust
#[laravel::test(app = create)]
async fn invoices_can_be_listed(app: Application) {
    app.get("/skeleton/invoices")
        .await
        .assert_ok()
        .assert_see("INV-001");
}
```

5. Document the route in `README.md` if applications are meant to link to it, using its handler path: `route!(laravel_skeleton::http::handlers::invoices::index)`.

Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
