use local_acp_adapter::{run_stdio, AdapterConfig};

fn main() {
    let config = AdapterConfig::from_env();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            eprintln!("hilo-local-acp failed to initialize runtime: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = runtime.block_on(run_stdio(config)) {
        eprintln!("hilo-local-acp exited with error: {error}");
        std::process::exit(1);
    }
}
