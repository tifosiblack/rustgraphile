//! Runs the binary: a served request from start to shutdown, and the errors of bad options.

use std::process::{Command, Output};

fn rustgraphile(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustgraphile"))
        .args(args)
        .output()
        .expect("run rustgraphile")
}

#[test]
fn watch_sql_prints_the_trigger_without_a_connection() {
    let output = rustgraphile(&["--database-url", "postgres://127.0.0.1:1/none", "watch-sql"]);
    assert!(output.status.success());
    let sql = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(sql.contains("EVENT TRIGGER"), "{sql}");
}

#[test]
fn bad_options_fail_with_their_reason() {
    for (args, message) in [
        (vec!["--plugins", "nope", "schema"], "unknown plugin `nope`"),
        (
            vec!["--oidc-issuer", "https://issuer.example"],
            "--oidc-issuer needs --oidc-client-id",
        ),
        (
            vec![
                "--oidc-issuer",
                "https://issuer.example",
                "--oidc-client-id",
                "explorer",
                "--oidc-token",
                "refresh",
            ],
            "--oidc-token must be `access` or `id`",
        ),
        (
            vec!["--jwt-secret", "s", "--jwt-algorithms", "none"],
            "unknown JWT algorithm `none`",
        ),
        (vec!["--jwks-file", "/does/not/exist"], "/does/not/exist"),
        (
            vec!["--persisted-queries", "/does/not/exist"],
            "No such file",
        ),
        (
            vec!["--upload-url", "nowhere", "schema"],
            "invalid upload url",
        ),
    ] {
        let output = rustgraphile(&args);
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

#[test]
fn every_builtin_plugin_shapes_the_printed_schema() {
    let output = rustgraphile(&[
        "--plugins",
        "filter,many-to-many,aggregates,fulltext-filter,fancy-mutations,uploads,reasonable-limits,rate-limits,order-by-related",
        "--index-policy",
        "warn",
        "schema",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sdl = String::from_utf8(output.stdout).expect("utf8 stdout");
    for part in [
        "aggregates",
        "onConflict",
        "scalar Upload",
        "matches: String",
        "__COUNT_ASC",
    ] {
        assert!(sdl.contains(part), "`{part}` is missing");
    }
}

#[cfg(unix)]
mod server {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// Kills the server if the test fails before it stops.
    struct Server(Child);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Sends one HTTP request and returns the whole response.
    fn request(port: u16, head: &str, body: &str) -> std::io::Result<String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        write!(
            stream,
            "{head} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\
             content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response)
    }

    #[test]
    fn serves_requests_until_it_is_interrupted() {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let mut server = Server(
            Command::new(env!("CARGO_BIN_EXE_rustgraphile"))
                .args(["--port", &port.to_string()])
                .args(["--default-role", "rustgraphile_anon", "--explorer"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("run rustgraphile"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while request(port, "GET /health", "").is_err() {
            assert!(Instant::now() < deadline, "the server did not start");
            std::thread::sleep(Duration::from_millis(50));
        }

        let query = r#"{ "query": "{ allPosts { totalCount } }" }"#;
        let response = request(port, "POST /graphql", query).expect("response");
        // The default role reads published posts only.
        assert!(response.contains(r#""totalCount":2"#), "{response}");
        let page = request(port, "GET /", "").expect("explorer");
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");

        let interrupted = Command::new("kill")
            .args(["-INT", &server.0.id().to_string()])
            .status()
            .expect("kill");
        assert!(interrupted.success());
        assert!(server.0.wait().expect("exit").success());
    }
}
