//! Check Windows-only source on Linux too; CLI reports and tests are explicit exceptions.
use quote::ToTokens;
use std::path::Path;
use syn::{visit::Visit, Attribute};

fn exempt(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        let text = a.to_token_stream().to_string();
        a.path().is_ident("test")
            || (a.path().is_ident("cfg") && text.contains("test") && !text.contains("not"))
            || (a.path().is_ident("allow") && text.contains("clippy :: print_stdout"))
    })
}
struct Policy {
    failures: Vec<String>,
}
impl<'ast> Visit<'ast> for Policy {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs = match item {
            syn::Item::Fn(i) => &i.attrs,
            syn::Item::Mod(i) => &i.attrs,
            syn::Item::Impl(i) => &i.attrs,
            _ => {
                syn::visit::visit_item(self, item);
                return;
            }
        };
        if !exempt(attrs) {
            syn::visit::visit_item(self, item);
        }
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = mac.path.segments.last().unwrap().ident.to_string();
        assert!(
            mac.path.segments.first().unwrap().ident != "log",
            "Use tracing, not uncorrelated log macros"
        );
        if ["println", "eprintln", "print", "eprint", "dbg"].contains(&name.as_str()) {
            self.failures.push(format!("{name}! bypasses tracing"));
        }
        syn::visit::visit_macro(self, mac);
    }
}
fn scan(path: &Path) {
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path);
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "rs")
            || path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("_tests.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let file = syn::parse_file(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if exempt(&file.attrs) {
            continue;
        }
        let mut policy = Policy { failures: vec![] };
        policy.visit_file(&file);
        assert!(policy.failures.is_empty(), "{}: {:?}. Use tracing in an operation span; explicitly allow only requested CLI report output.", path.display(), policy.failures);
    }
}
#[test]
fn shipped_app_and_media_libraries_cannot_bypass_tracing() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for name in [
        "desktop",
        "editor-core",
        "media-io",
        "recording-tools",
        "toolkit",
        "windows-capture",
        "disk",
        "cloud",
    ] {
        scan(&root.join(name).join("src"));
    }
}
#[test]
fn cloud_logs_have_one_correlated_sink() {
    fn scan_server(path: &Path) {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan_server(&path);
            } else if path.extension().is_some_and(|ext| ext == "ts")
                && path.file_name().unwrap() != "telemetry.ts"
            {
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(
                    !text.contains("console."),
                    "{} bypasses tracedLog",
                    path.display()
                );
            }
        }
    }
    scan_server(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../cloud/src/server"));
}
