use std::process::Command;

#[test]
fn schema_subcommand_prints_the_sdl() {
    let output = Command::new(env!("CARGO_BIN_EXE_rustgraphile"))
        .arg("schema")
        .output()
        .expect("run rustgraphile");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sdl = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(sdl.contains("type Query"));
    assert!(sdl.contains("type User"));
    assert!(sdl.contains("enum PostStatus"));
}

#[test]
fn filter_flags_shape_the_sdl() {
    let output = Command::new(env!("CARGO_BIN_EXE_rustgraphile"))
        .args([
            "--filter-allowed-operators",
            "equalTo,isNull",
            "--filter-no-logical-operators",
            "schema",
        ])
        .output()
        .expect("run rustgraphile");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sdl = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(sdl.contains("input StringFilter"));
    assert!(!sdl.contains("like: String"));
    assert!(!sdl.contains("and: [UserFilter"));
    assert!(sdl.contains("input UserToManyPostFilter"));

    let output = Command::new(env!("CARGO_BIN_EXE_rustgraphile"))
        .args(["--filter-no-relations", "schema"])
        .output()
        .expect("run rustgraphile");
    let sdl = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(sdl.contains("input UserFilter"));
    assert!(!sdl.contains("ToManyPostFilter"));
}
