fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let result = if args.len() == 2
        && (args[1] == "--identity-stdin" || args[1] == "--wallet-identity-stdin")
    {
        oracle_node::signer::wallet_identity_stdin()
    } else if args.len() == 3 && args[1] == "--config" {
        oracle_node::signer::serve(std::path::Path::new(&args[2]))
    } else if args.len() == 2 && args[1] == "--version" {
        println!("oracle-signer {}", env!("CARGO_PKG_VERSION"));
        return;
    } else {
        eprintln!("Usage: oracle-signer --config PATH | --identity-stdin | --version");
        std::process::exit(2);
    };
    if result.is_err() {
        // Do not leak credentials, request bodies or private serialization errors.
        eprintln!(
            "oracle-signer: operation failed; check credential delivery and protected policy configuration"
        );
        std::process::exit(1);
    }
}
