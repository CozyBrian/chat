//! Language servers, for finding your way around code under review: where a
//! symbol is defined, where else it's used, what it is. The panes are read-only,
//! so servers are only told what's on disk.
mod client;
pub mod install;
pub mod position;
mod registry;
mod server;

pub use client::{Client, Incoming};
pub use registry::{ServerSpec, language_id, root_for};
pub use registry::{proxy_missing, which};
pub use registry::{path, unique, uri};
pub use server::Encoding;
pub use server::{Server, Status, initialize_params, install_hint};

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use lsp_types::{
        DocumentHighlightParams, GotoDefinitionParams, GotoDefinitionResponse, HoverParams, Position, ReferenceContext, ReferenceParams,
        TextDocumentIdentifier, TextDocumentPositionParams,
        request::{DocumentHighlightRequest, GotoDefinition, HoverRequest, Initialize, References},
    };

    /// A real round trip: start clangd, open a file, ask where a call goes.
    #[test]
    fn finds_a_definition_with_clangd() {
        let Some(clangd) = which("clangd", None) else { return };
        let dir = std::env::temp_dir().join(format!("chat-lsp-clangd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("main.c");
        let text = "int twice(int x) { return x * 2; }\nint main(void) { return twice(21); }\n";
        std::fs::write(&file, text).unwrap();

        let spec = ServerSpec::defaults().into_iter().find(|s| s.name == "clangd").unwrap();
        let (client, _incoming) = Client::spawn(clangd.to_str().unwrap(), &spec.args, &dir, None).unwrap();
        let mut server = Server::new(spec.clone(), dir.clone(), Status::Starting, Some(client.clone()));
        server.open(&file, "c", text.into());
        let result = block_on(client.call::<Initialize>(initialize_params(&spec, &dir))).unwrap();
        server.ready(result);
        assert_eq!(server.status, Status::Ready);

        // `twice` in `main`, on the second line.
        let at = TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri(&file).unwrap() },
            position: Position::new(1, 26),
        };
        let params = GotoDefinitionParams { text_document_position_params: at, work_done_progress_params: Default::default(), partial_result_params: Default::default() };
        let found = block_on(client.call::<GotoDefinition>(params)).unwrap().expect("a definition");
        let first = match found {
            GotoDefinitionResponse::Scalar(l) => (l.uri, l.range),
            GotoDefinitionResponse::Array(ls) => (ls[0].uri.clone(), ls[0].range),
            GotoDefinitionResponse::Link(ls) => (ls[0].target_uri.clone(), ls[0].target_selection_range),
        };
        assert_eq!(dunce::canonicalize(path(&first.0).unwrap()).unwrap(), dunce::canonicalize(&file).unwrap());
        assert_eq!(first.1.start, Position::new(0, 4));

        // The other requests the panes make, at the same place.
        let doc = || TextDocumentIdentifier { uri: uri(&file).unwrap() };
        let at = || TextDocumentPositionParams { text_document: doc(), position: Position::new(1, 26) };
        let highlights = block_on(client.call::<DocumentHighlightRequest>(DocumentHighlightParams {
            text_document_position_params: at(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        }))
        .unwrap()
        .unwrap_or_default();
        // Only the call is in this file's `main`; the definition is too.
        let lines: Vec<u32> = highlights.iter().map(|h| h.range.start.line).collect();
        assert!(lines.contains(&0) && lines.contains(&1), "{lines:?}");

        let references = block_on(client.call::<References>(ReferenceParams {
            text_document_position: at(),
            context: ReferenceContext { include_declaration: true },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        }))
        .unwrap()
        .unwrap_or_default();
        // The temporary folder is reached through a symlink, so clangd names the
        // file both ways; the list shows each place once.
        let places = unique(references.into_iter().map(|l| (path(&l.uri).unwrap(), l.range)).collect());
        assert_eq!(places.len(), 2, "{places:?}");

        let hover = block_on(client.call::<HoverRequest>(HoverParams { text_document_position_params: at(), work_done_progress_params: Default::default() }))
            .unwrap()
            .expect("hover");
        assert!(serde_json::to_string(&hover.contents).unwrap().contains("twice"));

        // clangd counts in UTF-8 when asked.
        assert_eq!(server.encoding, Encoding::Utf8);
        client.shutdown();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Install a default server into a scratch folder, start it at `dir` with
    /// `file` open, and hand back its client.
    fn installed_server(name: &str, dir: &std::path::Path, file: &std::path::Path, language: &'static str) -> std::sync::Arc<Client> {
        let spec = ServerSpec::defaults().into_iter().find(|s| s.name == name).unwrap();
        let path = std::env::var("PATH").ok();
        let done = install::install(&spec, path.as_deref(), false);
        let bin = done.result.unwrap_or_else(|e| panic!("{name}: {e}\n{}", done.output.join("\n")));
        let mut spec = spec;
        spec.options = install::options(&spec, dir);
        let (client, _incoming) = Client::spawn(bin.to_str().unwrap(), &spec.args, dir, path.as_deref()).unwrap();
        let mut server = Server::new(spec.clone(), dir.to_path_buf(), Status::Starting, Some(client.clone()));
        let result = block_on(client.call::<Initialize>(initialize_params(&spec, dir))).unwrap();
        server.ready(result);
        server.open(file, language, std::fs::read_to_string(file).unwrap());
        // Kept open for the requests that follow.
        std::mem::forget(server);
        client
    }

    /// Markdown (marksman), SVG (lemminx) and Astro, each installed as a user
    /// would get it and asked something real.
    #[test]
    #[ignore = "downloads language servers"]
    fn installs_and_drives_markdown_svg_and_astro() {
        let base = std::env::temp_dir().join(format!("chat-lsp-more-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("site");
        std::fs::create_dir_all(dir.join("src/pages")).unwrap();
        let dir = dunce::canonicalize(&dir).unwrap();
        // SAFETY: the only test that sets it, and it's run on its own.
        unsafe { std::env::set_var("CHAT_CONFIG_DIR", base.join("config")) };
        let at = |file: &std::path::Path, line, col| TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri(file).unwrap() },
            position: Position::new(line, col),
        };

        // Markdown: a link to a heading goes to it.
        let notes = dir.join("NOTES.md");
        std::fs::write(&notes, "# Intro\n\nSee [the intro](#intro).\n").unwrap();
        let md = installed_server("marksman", &dir, &notes, "markdown");
        let params = GotoDefinitionParams { text_document_position_params: at(&notes, 2, 8), work_done_progress_params: Default::default(), partial_result_params: Default::default() };
        let found = block_on(md.call::<GotoDefinition>(params)).unwrap().expect("marksman finds the heading");
        let line = match found {
            GotoDefinitionResponse::Scalar(l) => l.range.start.line,
            GotoDefinitionResponse::Array(ls) => ls[0].range.start.line,
            GotoDefinitionResponse::Link(ls) => ls[0].target_selection_range.start.line,
        };
        assert_eq!(line, 0);
        md.shutdown();

        // SVG: its elements are the document's outline.
        let logo = dir.join("logo.svg");
        std::fs::write(&logo, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">\n  <rect width=\"10\" height=\"10\"/>\n</svg>\n").unwrap();
        let svg = installed_server("lemminx", &dir, &logo, "svg");
        let symbols = block_on(svg.request("textDocument/documentSymbol", serde_json::json!({ "textDocument": { "uri": uri(&logo).unwrap() } }))).unwrap();
        let text = symbols.to_string();
        assert!(text.contains("\"svg\"") && text.contains("\"rect\""), "{text}");
        svg.shutdown();

        // Astro: the frontmatter's TypeScript is understood in the template.
        let page = dir.join("src/pages/index.astro");
        std::fs::write(&page, "---\nconst greeting: string = \"hi\";\n---\n<h1>{greeting}</h1>\n").unwrap();
        let astro = installed_server("astro-ls", &dir, &page, "astro");
        let hover = (0..40).find_map(|_| {
            let got = block_on(astro.call::<HoverRequest>(HoverParams { text_document_position_params: at(&page, 3, 7), work_done_progress_params: Default::default() })).ok().flatten();
            if got.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            got
        });
        let hover = serde_json::to_string(&hover.expect("astro hovers the frontmatter's const").contents).unwrap();
        assert!(hover.contains("greeting") && hover.contains("string"), "{hover}");
        astro.shutdown();
        std::fs::remove_dir_all(&base).ok();
    }
}
