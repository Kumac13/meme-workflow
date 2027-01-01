fn main() {
    std::process::exit(meme_flow::cli::main(std::env::args_os().skip(1)))
}
