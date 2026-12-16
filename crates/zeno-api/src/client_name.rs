//! The grammar of `Client.name`, which scopes a program's operation ids
//! (`docs/contracts.md`, section 6.4).

/// The most characters a name may have.
pub const MOST_CHARACTERS: usize = 64;

/// The grammar, worded for a refusal.
pub const GRAMMAR: &str =
    "1 to 64 lowercase letters, digits, '-', '_' and '.', starting with a letter";

/// Whether `name` fits the grammar, and why not when it does not.
pub fn check(name: &str) -> Result<(), String> {
    let mut characters = name.chars();
    let starts_with_letter = characters.next().is_some_and(|first| first.is_ascii_lowercase());
    let rest_fit = characters
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    if starts_with_letter && rest_fit && name.len() <= MOST_CHARACTERS {
        return Ok(());
    }
    Err(format!(
        "operation ids are kept by the name the program's Hello gave, {name:?}, which is not a \
         name: a name is {GRAMMAR}"
    ))
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn a_name_is_lowercase_letters_digits_and_three_marks_starting_with_a_letter() {
        for good in ["lookout", "lookout.laptop", "a", "x-1_2.y", &"a".repeat(64)] {
            assert_eq!(check(good), Ok(()), "{good}");
        }
        for bad in ["", "Lookout!", "1lookout", "-x", "look out", "lookOut", &"a".repeat(65)] {
            let refused = check(bad).expect_err(bad);
            assert!(refused.contains(super::GRAMMAR), "{refused}");
        }
    }
}
