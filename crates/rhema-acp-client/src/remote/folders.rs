//! Remote directory listing over native SSH.

use super::*;
use ssh_client::{SshClient, block_on_ssh};

/// Lists the folder names directly inside `directory` on a remote environment.
/// The output is NUL-separated so names with newlines, quotes, and spaces survive.
pub(crate) fn folder_list_script(directory: &str) -> String {
    format!(
        "set -eu\n\
         dir={}\n\
         if [ ! -d \"$dir\" ]; then exit 0; fi\n\
         for entry in \"$dir\"/* \"$dir\"/.[!.]* \"$dir\"/..?*; do\n\
           [ -d \"$entry\" ] || continue\n\
           printf '%s\\0' \"${{entry##*/}}\"\n\
         done\n",
        shell_quote(directory)
    )
}

/// Lists the folder names directly inside `directory` on a remote environment.
pub fn list_folders(environment: &RemoteEnvironment, directory: &str) -> Result<Vec<String>> {
    environment.validate()?;
    block_on_ssh(async {
        let client = SshClient::connect_bounded(environment).await?;
        let output = client
            .exec(
                &folder_list_script(directory),
                None,
                FOLDER_LIST_TIMEOUT,
                "the remote folder listing",
            )
            .await;
        let _ = client.disconnect().await;
        let output = output?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr.trim();
            if message.is_empty() {
                bail!("the remote shell exited with {}", output.status);
            }
            bail!("{message}");
        }
        let mut folders: Vec<String> = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .filter_map(|name| std::str::from_utf8(name).ok().map(str::to_owned))
            .collect();
        folders.sort_by(|a, b| {
            a.to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| a.cmp(b))
        });
        folders.truncate(FOLDER_LIST_LIMIT);
        Ok(folders)
    })
}
