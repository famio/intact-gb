use std::process::ExitCode;
use std::{env, fs};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let [_, input, output] = args.as_slice() else {
        eprintln!("usage: sm83-asm <input.asm> <output.bin>");
        return ExitCode::from(2);
    };
    let source = match fs::read_to_string(input) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("{input}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let bytes = match sm83_asm::assemble(&source) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("{input}:{}: {}", e.line, e.message);
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = fs::write(output, &bytes) {
        eprintln!("{output}: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
