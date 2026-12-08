//! `klang` — CLI and `klang mcp` stdio client for `klangd`.
#![expect(clippy::print_stdout, reason = "CLI output")]

fn main() {
    println!(
        "klang v2 CLI/MCP scaffold (protocol={})",
        klang_client::CLIENT_PROTOCOL_VERSION
    );
}
