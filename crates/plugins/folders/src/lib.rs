//! Chat folders: list, create, and move the current chat, another chat or a panel item into a
//! folder owned by the current person.

use icarus_plugin_api::{
    ABI, Access, Call, Capability, FolderRef, JsonSchema, Manifest, Plugin, PromptPart, Section,
    Tool, ToolOut, schema_of,
};
use serde::Deserialize;
use uuid::Uuid;

pub struct Folders;

static MANIFEST: Manifest = Manifest {
    id: "folders",
    name: "Chat folders",
    version: "0.1.0",
    description: "Lets the assistant list and create chat folders and move chats or items into folders.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Tools,
        Capability::Objects,
        Capability::Prompt(PromptPart::Rules),
    ],
};

const RULES: &str = "Chat folders are the person's personal sidebar organization. Call `list_folders`, `create_folder` or `move_to_folder` only when the person asks to list their folders, create a folder, or put a chat or item into a folder; do not organize chats on your own guess. Creating a folder does not move anything until the person asks. If the named folder does not exist, do not silently create it: say it is missing and create it only when the person asks or agrees. Renaming, deleting, collapsing and reordering folders are not available through these tools: point the person to the panel. Private chats cannot change folders.";

#[derive(JsonSchema, Deserialize)]
struct CreateFolderArgs {
    /// The new folder's name: at most 64 characters.
    name: String,
}

#[derive(JsonSchema, Deserialize)]
struct MoveToFolderArgs {
    /// The folder's name or id. A name matches case-insensitively and must be unique.
    folder: String,
    /// The chat UUID to move; omit it to move the current chat.
    #[serde(default)]
    chat_id: Option<String>,
    /// The panel item UUID to move; omit it to move a chat instead.
    #[serde(default)]
    item_id: Option<String>,
}

/// Resolve a folder argument: an id when it matches one, otherwise an exact case-insensitive
/// name. A duplicate name asks for the id instead of picking one arbitrarily.
fn find_folder(folders: &[FolderRef], query: &str) -> std::result::Result<FolderRef, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("a folder name or id is required".to_owned());
    }
    if let Ok(id) = Uuid::parse_str(query)
        && let Some(folder) = folders.iter().find(|folder| folder.id == id)
    {
        return Ok(folder.clone());
    }
    let wanted = query.to_lowercase();
    let matches: Vec<&FolderRef> = folders
        .iter()
        .filter(|folder| folder.name.trim().to_lowercase() == wanted)
        .collect();
    match matches.as_slice() {
        [] => Err(format!(
            "no folder named “{query}”. Call list_folders to see the available folders."
        )),
        [folder] => Ok((*folder).clone()),
        many => Err(format!(
            "more than one folder is named “{query}”; use the folder id: {}",
            many.iter()
                .map(|folder| folder.id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn describe_target(chat_id: Option<Uuid>, item_id: Option<Uuid>) -> &'static str {
    if item_id.is_some() {
        "the item"
    } else if chat_id.is_some() {
        "the chat"
    } else {
        "this chat"
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Folders {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        let text = if call.private {
            "This is a private conversation: folders cannot be changed here. `list_folders` can list the person's folders, but creating a folder or moving a chat or item is unavailable; tell the person to use a regular chat for that."
        } else {
            RULES
        };
        vec![Section::rules("Folders", text).order(50)]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::read(
                "list_folders",
                "List the person's own chat folders with their names and ids; call only when the person asks what folders they have or the assistant needs the exact folder list",
            )
            .min_access(Access::User)
            .handle(|_args: serde_json::Value, call: Call| async move {
                let folders = match call.objects.folders().await {
                    Ok(folders) => folders,
                    Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                };
                if folders.is_empty() {
                    return Ok(ToolOut::text("You have no chat folders yet."));
                }
                let mut lines: Vec<String> = folders
                    .iter()
                    .map(|folder| format!("- {} (id: {})", folder.name, folder.id))
                    .collect();
                lines.sort();
                Ok(ToolOut::text(lines.join("\n")))
            }),
            Tool::write(
                "create_folder",
                "Create a chat folder for the person; call only when the person asks for a new folder",
            )
            .min_access(Access::User)
            .schema(schema_of::<CreateFolderArgs>())
            .handle(|args: CreateFolderArgs, call: Call| async move {
                if call.private {
                    return Ok(ToolOut::error(
                        "folders cannot be changed in a private chat",
                    ));
                }
                let name = match icarus_core::clean_folder_name(&args.name) {
                    Ok(name) => name,
                    Err(error) => return Ok(ToolOut::error(error)),
                };
                let folders = match call.objects.folders().await {
                    Ok(folders) => folders,
                    Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                };
                let lowered = name.to_lowercase();
                if let Some(existing) = folders
                    .into_iter()
                    .find(|folder| folder.name.trim().to_lowercase() == lowered)
                {
                    return Ok(ToolOut::text(format!(
                        "A folder named “{}” already exists (id: {}); nothing was created.",
                        existing.name, existing.id
                    )));
                }
                let folder = match call.objects.create_folder(&name).await {
                    Ok(folder) => folder,
                    Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                };
                Ok(ToolOut::text(format!(
                    "Created folder “{}” (id: {}).",
                    folder.name, folder.id
                )))
            }),
            Tool::write(
                "move_to_folder",
                "Move the current chat, another chat or a panel item into one of the person's folders; call only when the person asks to file or move something into a folder",
            )
            .min_access(Access::User)
            .schema(schema_of::<MoveToFolderArgs>())
            .handle(|args: MoveToFolderArgs, call: Call| async move {
                if call.private {
                    return Ok(ToolOut::error(
                        "folders cannot be changed in a private chat",
                    ));
                }
                if args.chat_id.is_some() && args.item_id.is_some() {
                    return Ok(ToolOut::error(
                        "pass either chat_id or item_id, not both",
                    ));
                }
                let chat_id = match args.chat_id.as_deref().map(Uuid::parse_str).transpose() {
                    Ok(id) => id,
                    Err(_) => return Ok(ToolOut::error("chat_id must be a UUID")),
                };
                let item_id = match args.item_id.as_deref().map(Uuid::parse_str).transpose() {
                    Ok(id) => id,
                    Err(_) => return Ok(ToolOut::error("item_id must be a UUID")),
                };
                let folders = match call.objects.folders().await {
                    Ok(folders) => folders,
                    Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                };
                let folder = match find_folder(&folders, &args.folder) {
                    Ok(folder) => folder,
                    Err(error) => return Ok(ToolOut::error(error)),
                };
                let moved = if let Some(item_id) = item_id {
                    call.objects.set_item_folder(item_id, Some(folder.id)).await
                } else if let Some(chat_id) = chat_id {
                    call.objects.set_folder(chat_id, Some(folder.id)).await
                } else {
                    match call.chat_id() {
                        Ok(chat_id) => call.objects.set_folder(chat_id, Some(folder.id)).await,
                        Err(_) => {
                            return Ok(ToolOut::error(
                                "there is no current chat to move; pass chat_id or item_id",
                            ));
                        }
                    }
                };
                if let Err(error) = moved {
                    return Ok(ToolOut::error(format!("{error:#}")));
                }
                Ok(ToolOut::text(format!(
                    "Moved {} into the folder “{}”.",
                    describe_target(chat_id, item_id),
                    folder.name
                )))
            }),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, id: &str) -> FolderRef {
        FolderRef {
            id: id.parse().unwrap(),
            name: name.to_owned(),
        }
    }

    #[test]
    fn a_folder_is_found_by_id_and_by_case_insensitive_name() {
        let folders = vec![
            folder("Work", "11111111-1111-4111-8111-111111111111"),
            folder("Design", "22222222-2222-4222-8222-222222222222"),
        ];
        assert_eq!(
            find_folder(&folders, "11111111-1111-4111-8111-111111111111")
                .unwrap()
                .name,
            "Work"
        );
        assert_eq!(find_folder(&folders, "  design ").unwrap().name, "Design");
    }

    #[test]
    fn missing_and_duplicate_names_are_explained() {
        let folders = vec![
            folder("Work", "11111111-1111-4111-8111-111111111111"),
            folder("work", "22222222-2222-4222-8222-222222222222"),
        ];
        let missing = find_folder(&folders, "Legal").unwrap_err();
        assert!(missing.contains("no folder named “Legal”"));
        let duplicate = find_folder(&folders, "WORK").unwrap_err();
        assert!(duplicate.contains("more than one folder"));
        assert!(duplicate.contains("11111111-1111-4111-8111-111111111111"));
        assert!(duplicate.contains("22222222-2222-4222-8222-222222222222"));
        assert!(find_folder(&folders, "  ").is_err());
    }

    #[test]
    fn a_folders_own_id_wins_over_another_folder_named_like_a_uuid() {
        let folders = vec![
            folder("id-name", "22222222-2222-4222-8222-222222222222"),
            folder(
                "11111111-1111-4111-8111-111111111111",
                "33333333-3333-4333-8333-333333333333",
            ),
        ];
        assert_eq!(
            find_folder(&folders, "22222222-2222-4222-8222-222222222222")
                .unwrap()
                .name,
            "id-name"
        );
        assert_eq!(
            find_folder(&folders, "11111111-1111-4111-8111-111111111111")
                .unwrap()
                .name,
            "11111111-1111-4111-8111-111111111111"
        );
    }
}
