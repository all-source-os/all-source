//! What each SDK's release is made of: the file that declares its version, the
//! tags that release it, and the registry URL that answers 200 once it is out.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sdk {
    TypeScript,
    Python,
    Go,
    Rust,
}

pub const ALL: [Sdk; 4] = [Sdk::TypeScript, Sdk::Python, Sdk::Go, Sdk::Rust];

pub const GO_MODULE: &str = "github.com/all-source-os/all-source/sdks/go";

impl Sdk {
    pub fn parse(name: &str) -> Option<Sdk> {
        match name {
            "typescript" | "ts" => Some(Sdk::TypeScript),
            "python" | "py" => Some(Sdk::Python),
            "go" => Some(Sdk::Go),
            "rust" | "rs" => Some(Sdk::Rust),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Sdk::TypeScript => "typescript",
            Sdk::Python => "python",
            Sdk::Go => "go",
            Sdk::Rust => "rust",
        }
    }

    pub fn version_file(self) -> &'static str {
        match self {
            Sdk::TypeScript => "sdks/typescript/package.json",
            Sdk::Python => "sdks/python-client/pyproject.toml",
            Sdk::Go => "sdks/go/version.go",
            Sdk::Rust => "sdks/rust/Cargo.toml",
        }
    }

    /// Reads the version out of the contents of `version_file()`.
    pub fn parse_version(self, contents: &str) -> Option<String> {
        match self {
            Sdk::TypeScript => serde_json::from_str::<serde_json::Value>(contents)
                .ok()?
                .get("version")?
                .as_str()
                .map(str::to_owned),
            // The first top-level `version = "..."` is the package's own;
            // dependency tables come after it in both files.
            Sdk::Python | Sdk::Rust => contents
                .lines()
                .find_map(|l| l.strip_prefix("version = \""))
                .and_then(|rest| rest.split('"').next())
                .map(str::to_owned),
            Sdk::Go => contents
                .lines()
                .find_map(|l| l.split_once("Version = \""))
                .and_then(|(_, rest)| rest.split('"').next())
                .map(str::to_owned),
        }
    }

    /// Tags that release `version`. The Go proxy only resolves a module in a
    /// subdirectory from a `<subdir>/v<version>` tag; `sdk-go-v<version>` keeps
    /// the repo's per-SDK naming next to it.
    pub fn tags(self, version: &str) -> Vec<String> {
        let mut tags = vec![format!("sdk-{}-v{version}", self.name())];
        if self == Sdk::Go {
            tags.push(format!("sdks/go/v{version}"));
        }
        tags
    }

    /// The registry URL that returns 200 once `version` is published.
    pub fn registry_url(self, version: &str) -> String {
        match self {
            Sdk::TypeScript => format!("https://registry.npmjs.org/@allsourcedev/client/{version}"),
            Sdk::Python => format!("https://pypi.org/pypi/allsource-client/{version}/json"),
            Sdk::Go => format!("https://proxy.golang.org/{GO_MODULE}/@v/v{version}.info"),
            Sdk::Rust => format!("https://crates.io/api/v1/crates/allsource/{version}"),
        }
    }

    /// Whether pushing a tag publishes this SDK. Rust is published with
    /// `cargo publish` by the release skill, so its tag alone ships nothing.
    pub fn published_by_tag(self) -> bool {
        self != Sdk::Rust
    }

    /// Whether the registry may be asked about a version before its tag
    /// exists. The Go proxy and sum.golang.org cache a lookup of an unknown
    /// version as "not found" for a while, so asking first delays the
    /// release; the tag check already proves Go was not released.
    pub fn probe_before_tag(self) -> bool {
        self != Sdk::Go
    }
}

pub fn is_semver(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}
