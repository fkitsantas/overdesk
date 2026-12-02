use super::*;

#[test]
fn an_answer_is_an_absolute_path_and_only_windows_gives_one() {
    // Every Windows user profile has a Downloads folder; nowhere else answers.
    assert_eq!(downloads_dir().is_some_and(|p| p.is_absolute()), cfg!(windows));
}
