use zed_extension_api::{self as zed, LanguageServerId, Result};

const SERVER: &str = "markdown-img-paste-server";

struct MarkdownImgPaste;

impl zed::Extension for MarkdownImgPaste {
    fn new() -> Self {
        MarkdownImgPaste
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let command = worktree.which(SERVER).ok_or_else(|| {
            format!(
                "`{SERVER}` was not found on your PATH. Install it from the extension repo with \
                 `cargo install --path server`, then restart Zed."
            )
        })?;
        Ok(zed::Command {
            command,
            args: vec![],
            env: worktree.shell_env(),
        })
    }
}

zed::register_extension!(MarkdownImgPaste);
