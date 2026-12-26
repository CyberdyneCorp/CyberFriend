//! The built interface, served from its directory and from nowhere else.
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    browser::{Answer, Browser},
    console::TestConsole,
};

/// A directory with these files, removed at the end.
pub struct Bundle {
    pub path: PathBuf,
}

impl Bundle {
    pub fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let directory = format!("cyberfriend-bundle-{}-{name}", std::process::id());
        let path = std::env::temp_dir().join(directory);
        for (file, text) in files {
            write(&path.join(file), text);
        }
        Self { path }
    }

    async fn served(&self) -> Browser {
        let console = TestConsole::new().await;
        console.rebuilt(|console| console.directory = Some(self.path.clone()))
    }
}

impl Drop for Bundle {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

async fn get(browser: &Browser, path: &str) -> Answer {
    browser.get(path).send().await
}

#[tokio::test]
async fn files_are_served_with_their_type_and_a_directory_with_its_index() {
    let bundle = Bundle::new(
        "types",
        &[
            ("index.html", "home"),
            ("_app/start.js", "code"),
            ("_app/style.css", "looks"),
            ("help/index.html", "help"),
        ],
    );
    let browser = bundle.served().await;
    for (path, text, media_type) in [
        ("/", "home", "text/html; charset=utf-8"),
        ("/_app/start.js", "code", "text/javascript; charset=utf-8"),
        ("/_app/style.css", "looks", "text/css; charset=utf-8"),
        ("/help/", "help", "text/html; charset=utf-8"),
    ] {
        let answer = get(&browser, path).await;
        assert_eq!(answer.status, 200, "{path}");
        assert_eq!(answer.text, text, "{path}");
        assert_eq!(answer.header("content-type"), media_type, "{path}");
        assert_eq!(answer.header("x-content-type-options"), "nosniff", "{path}");
    }
    let without_slash = get(&browser, "/help").await;
    assert_eq!(without_slash.status, 307);
    assert!(without_slash.location().ends_with("/help/"));
}

#[tokio::test]
async fn nothing_outside_the_directory_is_served() {
    let bundle = Bundle::new(
        "escape",
        &[("public/index.html", "home"), ("secret", "key")],
    );
    let outside = bundle.path.join("secret");
    std::os::unix::fs::symlink(&outside, bundle.path.join("public/link")).unwrap();
    let console = TestConsole::new().await;
    let public = bundle.path.join("public");
    let browser = console.rebuilt(|console| console.directory = Some(public));
    for path in [
        "/../secret",
        "/%2e%2e/secret",
        "/..%2fsecret",
        "/x/../../secret",
        "/link",
        "//etc/passwd",
        "/secret%00",
    ] {
        let answer = get(&browser, path).await;
        assert_eq!(answer.status, 404, "{path}");
        assert!(!answer.text.contains("key"), "{path}");
    }
}

#[tokio::test]
async fn a_missing_file_is_the_bundles_own_404_page() {
    let plain = Bundle::new("plain", &[("index.html", "home")]);
    let answer = get(&plain.served().await, "/nope").await;
    assert_eq!((answer.status.as_u16(), &*answer.text), (404, "Not Found"));
    let bundle = Bundle::new("own", &[("404.html", "lost?")]);
    let answer = get(&bundle.served().await, "/nope").await;
    assert_eq!((answer.status.as_u16(), &*answer.text), (404, "lost?"));
}

#[tokio::test]
async fn an_unchanged_file_is_not_sent_again() {
    let bundle = Bundle::new("etag", &[("index.html", "home")]);
    let browser = bundle.served().await;
    let first = get(&browser, "/").await;
    let current = ("If-None-Match", first.header("etag"));
    let again = browser.get("/").header(current).send().await;
    assert_eq!((again.status.as_u16(), &*again.text), (304, ""));
    let since = ("If-Modified-Since", first.header("last-modified"));
    assert_eq!(browser.get("/").header(since).send().await.status, 304);
    let stale = browser.get("/").header(("If-None-Match", "\"other\""));
    assert_eq!(stale.send().await.text, "home");
}
