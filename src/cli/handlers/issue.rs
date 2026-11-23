//! Issue context packager CLI handler

use anyhow::Result;
use xavier::codebase::issue_context::{pack_issue, save_pack};

/// Handle `xavier issue pack <id> [--repo <repo>]`
pub async fn handle_issue_pack(id: &str, repo: Option<String>) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "Invalid issue identifier '{}': must be alphanumeric (no path traversal allowed)",
        id
    );

    let repo_name = repo.as_deref().unwrap_or("xavier");
    println!(
        "Packaging GitHub issue #{} from repository '{}'...",
        id, repo_name
    );

    let pack = pack_issue(id, repo_name).await?;

    let out_dir = crate::settings::XavierSettings::resolve_data_dir().join("issue_packs");
    tokio::fs::create_dir_all(&out_dir).await?;
    let out_path = out_dir.join(format!("{}.json", id));
    let out_path_str = out_path.to_string_lossy().to_string();

    save_pack(&pack, &out_path_str).await?;

    let json_str = serde_json::to_string_pretty(&pack)?;
    println!("{}", json_str);
    println!("\n✅ Issue context pack saved to {}", out_path.display());

    Ok(())
}
