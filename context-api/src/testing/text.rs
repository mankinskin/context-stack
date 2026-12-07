//! Generated texts.

/// A text of `len` chars that takes a while to read.
pub fn words(len: usize) -> String {
    let words = [
        "alpha", "beta", "gamma", "delta", "eps", "zeta", "eta", "theta",
        "iota", "kappa",
    ];
    let mut seed: u64 = 7;
    let mut text = String::new();
    while text.len() < len {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        text.push_str(words[(seed >> 33) as usize % words.len()]);
        text.push(' ');
    }
    text.truncate(len);
    text
}
