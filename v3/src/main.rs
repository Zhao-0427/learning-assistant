fn main() {
    if let Err(e) = learning_assistant::cli::run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
