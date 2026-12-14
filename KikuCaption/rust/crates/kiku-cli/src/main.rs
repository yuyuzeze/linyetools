use clap::Parser;

#[tokio::main]
async fn main() {
    kiku_cli::enable_utf8_stdio();
    let cli = kiku_cli::Cli::parse();
    if let Err(err) = kiku_cli::execute(cli).await {
        eprintln!("kiku-cli: {err}");
        std::process::exit(1);
    }
}
