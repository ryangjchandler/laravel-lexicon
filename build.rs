fn main() {
    // Recompile when a migration is added, edited, or renamed, because
    // `laravel::db::migrations!` reads the directory at compile time.
    println!("cargo::rerun-if-changed=database/migrations");
}
