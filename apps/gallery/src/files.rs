//! The sample project the gallery shows in its explorer: invented names and short invented
//! contents, enough to scroll and to type into.

use taco_ui::widgets::TreeNode;

pub fn tree() -> Vec<TreeNode> {
    vec![
        TreeNode::folder(
            "src",
            "src",
            vec![
                TreeNode::file("src/main.rs", "main.rs"),
                TreeNode::file("src/lib.rs", "lib.rs"),
                TreeNode::folder(
                    "src/widgets",
                    "widgets",
                    vec![
                        TreeNode::file("src/widgets/list.rs", "list.rs"),
                        TreeNode::file("src/widgets/tree.rs", "tree.rs"),
                        TreeNode::file("src/widgets/input.rs", "input.rs"),
                    ],
                ),
            ],
        ),
        TreeNode::folder(
            "examples",
            "examples",
            vec![TreeNode::file("examples/hello.rs", "hello.rs"), TreeNode::file("examples/tour.rs", "tour.rs")],
        ),
        TreeNode::folder(
            "docs",
            "docs",
            vec![TreeNode::file("docs/design.md", "design.md"), TreeNode::file("docs/keys.md", "keys.md")],
        ),
        TreeNode::file("Cargo.toml", "Cargo.toml"),
        TreeNode::file("README.md", "README.md"),
    ]
}

pub fn content(path: &str) -> String {
    match path {
        "README.md" => "# Demo project\n\nA project that exists only to fill the explorer.\n\nOpen files from the tree on the left. Each opens in its own tab, and the editor keeps its text, caret and scroll position per tab.\n".to_owned(),
        "Cargo.toml" => "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nlog = \"0.4\"\n".to_owned(),
        p if p.ends_with(".md") => format!("# {p}\n\nNotes for {p}.\n\n- first point\n- second point\n"),
        p => {
            let mut s = format!("//! {p}\n\nuse std::collections::HashMap;\n\n");
            for i in 1..=60 {
                s.push_str(&format!(
                    "/// Item {i} of {p}.\npub fn item_{i}(map: &HashMap<String, u32>) -> u32 {{\n    map.get(\"item_{i}\").copied().unwrap_or({i})\n}}\n\n"
                ));
            }
            s.push_str("// Zażółć gęślą jaźń: accents and wide characters \u{4E2D}\u{6587} stay on the grid.\n");
            s
        }
    }
}

pub const COMMANDS: &[&str] = &[
    "Open file",
    "Save",
    "Save all",
    "Toggle explorer",
    "Toggle high contrast",
    "Toggle reduced motion",
    "Format document",
    "Find in files",
    "Go to line",
    "Go to symbol",
];
