use clap::error::ErrorKind as ClapErrorKind;

/// The words of a shell line; none for a blank line or a comment (`#` at
/// the start of the line).
pub(super) fn line_words(line: &str) -> Result<Vec<String>, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(Vec::new());
    }
    split(line)
}

/// Split a line into words: POSIX single quotes, double quotes (in which
/// `\` escapes `$`, `` ` ``, `"` and `\`) and backslash escapes outside
/// quotes. Unlike a POSIX shell, `#` inside a line is an ordinary character.
pub(super) fn split(line: &str) -> Result<Vec<String>, String> {
    enum State {
        Between,
        Word,
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut state = State::Between;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        state = match state {
            State::Between | State::Word => match c {
                c if c.is_whitespace() => {
                    if let State::Word = state {
                        words.push(std::mem::take(&mut word));
                    }
                    State::Between
                },
                '\\' => {
                    match chars.next() {
                        Some('\n') => {},
                        Some(escaped) => word.push(escaped),
                        None => return Err("unfinished escape at the end".into()),
                    }
                    State::Word
                },
                '\'' => State::Single,
                '"' => State::Double,
                c => {
                    word.push(c);
                    State::Word
                },
            },
            State::Single => match c {
                '\'' => State::Word,
                c => {
                    word.push(c);
                    State::Single
                },
            },
            State::Double => match c {
                '"' => State::Word,
                '\\' => {
                    match chars.next() {
                        Some('\n') => {},
                        Some(escaped @ ('$' | '`' | '"' | '\\')) =>
                            word.push(escaped),
                        Some(other) => {
                            word.push('\\');
                            word.push(other);
                        },
                        None => return Err("unclosed double quote".into()),
                    }
                    State::Double
                },
                c => {
                    word.push(c);
                    State::Double
                },
            },
        };
    }
    match state {
        State::Between => {},
        State::Word => words.push(word),
        State::Single => return Err("unclosed single quote".into()),
        State::Double => return Err("unclosed double quote".into()),
    }
    Ok(words)
}

/// Exit on a command line parse error; a missing `<VERTEX>` hints that
/// bash took an unquoted `#36` for a comment.
pub(crate) fn exit_on_parse_error(err: clap::Error) -> ! {
    use clap::error::{
        ContextKind,
        ContextValue,
    };
    let missing_vertex = err.kind() == ClapErrorKind::MissingRequiredArgument
        && matches!(
            err.get(ContextKind::InvalidArg),
            Some(ContextValue::Strings(args))
                if args.iter().any(|arg| arg == "<VERTEX>")
        );
    let _ = err.print();
    if missing_vertex {
        eprintln!("{VERTEX_HINT}");
    }
    std::process::exit(err.exit_code())
}

const VERTEX_HINT: &str =
    "hint: in bash, quote vertex references: '#36'";
