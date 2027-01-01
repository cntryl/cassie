//! The query files of SQLite's sqllogictest, run over pgwire.
//!
//! The larger files are split, so that their parts run side by side.

mod runner;
mod script;

macro_rules! file {
    ($name:literal) => {
        include_str!(concat!("../corpus/sqllogictest/", $name))
    };
}

/// Runs one part of a file and returns the lines of its failed checks, and why they failed.
fn run(script: &str, part: (usize, usize)) -> (Vec<usize>, String) {
    let report = runner::run(script, part);
    assert!(report.checks > 0, "the file has no checks");
    let (lines, problems): (Vec<_>, Vec<_>) = report.failures.into_iter().unzip();
    (lines, problems.join("\n"))
}

#[test]
fn should_pass_select1() {
    // Arrange
    let script = file!("select1.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_select2() {
    // Arrange
    let script = file!("select2.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_the_first_part_of_select3() {
    // Arrange
    let script = file!("select3.test");

    // Act
    let (failed, problems) = run(script, (0, 2));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_the_second_part_of_select3() {
    // Arrange
    let script = file!("select3.test");

    // Act
    let (failed, problems) = run(script, (1, 2));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// Refs #2762
#[test]
fn should_pass_the_first_part_of_select4() {
    // Arrange
    let script = file!("select4.test");

    // Act
    let (failed, problems) = run(script, (0, 4));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// Refs #2762
#[test]
fn should_pass_the_second_part_of_select4() {
    // Arrange
    let script = file!("select4.test");

    // Act
    let (failed, problems) = run(script, (1, 4));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// Refs #2762
#[test]
fn should_pass_the_third_part_of_select4() {
    // Arrange
    let script = file!("select4.test");

    // Act
    let (failed, problems) = run(script, (2, 4));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// Refs #2762
#[test]
fn should_pass_the_fourth_part_of_select4() {
    // Arrange
    let script = file!("select4.test");

    // Act
    let (failed, problems) = run(script, (3, 4));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// Its queries join 4 to 64 tables. Every third one runs, which are four for each size.
///
/// Refs #2762
#[test]
fn should_pass_the_first_part_of_select5() {
    // Arrange
    let script = file!("select5.test");

    // Act
    let (failed, problems) = run(script, (0, 6));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// Refs #2762
#[test]
fn should_pass_the_second_part_of_select5() {
    // Arrange
    let script = file!("select5.test");

    // Act
    let (failed, problems) = run(script, (3, 6));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_evidence_of_in() {
    // Arrange
    let script = file!("evidence/in1.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

/// The refused lines write `IN ()`, which PostgreSQL refuses too.
#[test]
fn should_refuse_only_an_empty_list_in_evidence_of_in() {
    // Arrange
    let script = file!("evidence/in2.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert_eq!(failed, [81, 88, 95, 102, 109, 119, 129, 139], "{problems}");
}

/// Line 88 assigns one column three times, which PostgreSQL refuses too. The other
/// lines read what it would have written.
#[test]
fn should_refuse_only_a_repeated_target_in_evidence_of_update() {
    // Arrange
    let script = file!("evidence/slt_lang_update.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert_eq!(failed, [88, 98, 104], "{problems}");
}

#[test]
fn should_pass_evidence_of_createview() {
    // Arrange
    let script = file!("evidence/slt_lang_createview.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_evidence_of_dropindex() {
    // Arrange
    let script = file!("evidence/slt_lang_dropindex.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_evidence_of_droptable() {
    // Arrange
    let script = file!("evidence/slt_lang_droptable.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}

#[test]
fn should_pass_evidence_of_dropview() {
    // Arrange
    let script = file!("evidence/slt_lang_dropview.test");

    // Act
    let (failed, problems) = run(script, (0, 1));

    // Assert
    assert!(failed.is_empty(), "{problems}");
}
