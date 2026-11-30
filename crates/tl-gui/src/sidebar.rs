//! Left Sidebar: live-filtered `egui_ltreeview` folder tree, folder context menu,
//! typed taxonomy filter panel (States / Collections / User Tags with AND/OR/NOT), and quick filters.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Color32, Id, RichText, ScrollArea, Ui};
use egui_ltreeview::{Action, NodeBuilder, TreeView, TreeViewBuilder};
use tl_core::domain::{RootId, TagNamespace};
use tl_core::storage::{FolderCountSummary, RootRecord, TagMatchMode, TaxonomyCount};

use crate::state::{StudioCommand, StudioState};

/// Hierarchical folder tree node representing a registered Library Root or nested OS directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderTreeNode {
    pub node_id: u64,
    pub root_id: RootId,
    pub is_root: bool,
    pub name: String,
    /// Relative path inside the Library Root (`""` for the root itself).
    pub rel_path: String,
    /// Absolute OS directory path on disk.
    pub abs_path: PathBuf,
    pub direct_count: usize,
    pub recursive_count: usize,
    pub children: Vec<FolderTreeNode>,
}

/// Build a 1:1 hierarchical folder tree from registered Library Roots and indexed folder counts.
pub fn build_folder_tree(
    roots: &[RootRecord],
    folder_counts: &[FolderCountSummary],
) -> Vec<FolderTreeNode> {
    let mut next_id: u64 = 1;
    let mut result = Vec::with_capacity(roots.len());

    for root in roots {
        let mut counts_by_rel: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for fc in folder_counts {
            if fc.root_id == root.id {
                counts_by_rel.insert(fc.rel_path.as_str(), (fc.direct_count, fc.recursive_count));
            }
        }
        let (root_direct, root_recursive) = counts_by_rel.get("").copied().unwrap_or((0, 0));
        let mut root_node = FolderTreeNode {
            node_id: next_id,
            root_id: root.id,
            is_root: true,
            name: root.label.clone(),
            rel_path: String::new(),
            abs_path: root.abs_path.clone(),
            direct_count: root_direct,
            recursive_count: root_recursive,
            children: Vec::new(),
        };
        next_id = next_id.saturating_add(1);

        let mut paths: Vec<&str> = counts_by_rel
            .keys()
            .copied()
            .filter(|rel| !rel.is_empty())
            .collect();
        paths.sort_unstable();

        for rel in paths {
            insert_folder_path(
                &mut root_node,
                root,
                rel,
                counts_by_rel.get(rel).copied().unwrap_or((0, 0)),
                &mut next_id,
            );
        }

        result.push(root_node);
    }

    result
}

fn insert_folder_path(
    parent: &mut FolderTreeNode,
    root: &RootRecord,
    full_rel: &str,
    counts: (usize, usize),
    next_id: &mut u64,
) {
    let mut current = parent;
    let mut prefix = String::new();
    let segments: Vec<&str> = full_rel.split('/').filter(|s| !s.is_empty()).collect();
    for (idx, seg) in segments.iter().enumerate() {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        let is_leaf = idx + 1 == segments.len();

        let existing_pos = current
            .children
            .iter()
            .position(|child| child.rel_path == prefix);
        let child_idx = if let Some(pos) = existing_pos {
            if is_leaf {
                current.children[pos].direct_count = counts.0;
                current.children[pos].recursive_count = counts.1;
            }
            pos
        } else {
            let abs_path = prefix
                .split('/')
                .fold(root.abs_path.clone(), |acc, part| acc.join(part));
            let (direct_count, recursive_count) = if is_leaf { counts } else { (0, 0) };
            let node = FolderTreeNode {
                node_id: *next_id,
                root_id: root.id,
                is_root: false,
                name: (*seg).to_owned(),
                rel_path: prefix.clone(),
                abs_path,
                direct_count,
                recursive_count,
                children: Vec::new(),
            };
            *next_id = next_id.saturating_add(1);
            current.children.push(node);
            current.children.len() - 1
        };
        current = &mut current.children[child_idx];
    }
}

/// Filter `nodes` live by case-insensitive substring on folder name or relative path,
/// preserving full ancestor chains for every matching node.
pub fn filter_folder_tree(nodes: &[FolderTreeNode], filter: &str) -> Vec<FolderTreeNode> {
    let needle = filter.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return nodes.to_vec();
    }
    nodes
        .iter()
        .filter_map(|node| filter_node(node, &needle))
        .collect()
}

fn filter_node(node: &FolderTreeNode, needle: &str) -> Option<FolderTreeNode> {
    let self_matches = node.name.to_ascii_lowercase().contains(needle)
        || node.rel_path.to_ascii_lowercase().contains(needle);
    let filtered_children: Vec<FolderTreeNode> = node
        .children
        .iter()
        .filter_map(|child| filter_node(child, needle))
        .collect();
    if self_matches {
        // Keep the matched node and its matched (or all, if leaf/direct match) descendants.
        let mut cloned = node.clone();
        if !filtered_children.is_empty() {
            cloned.children = filtered_children;
        }
        Some(cloned)
    } else if !filtered_children.is_empty() {
        // Ancestor preserved because at least one descendant matched.
        let mut ancestor = node.clone();
        ancestor.children = filtered_children;
        Some(ancestor)
    } else {
        None
    }
}

/// Render the Left Sidebar (Folder Tree + Taxonomy Filters + Quick Filters).
pub fn show_sidebar_contents(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
    ui.horizontal(|ui| {
        ui.heading("Folders");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("+ Root").clicked() {
                commands.push(StudioCommand::RequestAddLibraryRoot);
            }
            if state.has_active_filters() && ui.small_button("Clear").clicked() {
                commands.push(StudioCommand::ClearAllFilters);
            }
        });
    });

    let mut folder_filter = state.folder_filter_text.clone();
    if ui
        .add(
            egui::TextEdit::singleline(&mut folder_filter)
                .hint_text("Filter folders...")
                .desired_width(f32::INFINITY),
        )
        .changed()
    {
        commands.push(StudioCommand::SetFolderFilterText(folder_filter));
    }

    let mut include_subfolders = state.preferences.include_subfolders;
    if ui
        .checkbox(&mut include_subfolders, "Include Subfolders")
        .changed()
    {
        commands.push(StudioCommand::SetIncludeSubfolders(include_subfolders));
    }

    let all_selected = state.active_root_filter.is_none() && state.active_folder_filter.is_none();
    if ui
        .selectable_label(
            all_selected,
            format!("All Folders ({})", state.total_assets),
        )
        .clicked()
    {
        commands.push(StudioCommand::SelectFolderScope {
            root_id: None,
            folder_rel: None,
        });
    }

    ui.separator();

    ScrollArea::vertical()
        .id_salt("tl_sidebar_scroll")
        .show(ui, |ui| {
            show_folder_tree(ui, state, commands);
            ui.add_space(8.0);
            ui.separator();
            show_quick_filters(ui, state, commands);
            ui.add_space(6.0);
            ui.separator();
            show_taxonomy_filters(ui, state, commands);
        });
}

fn show_folder_tree(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
    let filtered = filter_folder_tree(&state.folder_tree, &state.folder_filter_text);
    if filtered.is_empty() {
        if state.roots.is_empty() {
            ui.label(RichText::new("No library roots registered.").weak());
        } else {
            ui.label(RichText::new("No matching folders.").weak());
        }
        return;
    }

    let mut node_lookup: BTreeMap<u64, FolderTreeNode> = BTreeMap::new();
    collect_lookup(&filtered, &mut node_lookup);

    let include_subfolders = state.preferences.include_subfolders;
    let (_resp, actions) = TreeView::new(Id::unique("tl_folder_tree")).show(ui, |builder| {
        for root_node in &filtered {
            render_tree_node(builder, root_node, include_subfolders, commands);
        }
    });

    for action in actions {
        if let Action::SetSelected(selected) = action
            && let Some(node_id) = selected.first()
            && let Some(node) = node_lookup.get(node_id)
        {
            commands.push(StudioCommand::SelectFolderScope {
                root_id: Some(node.root_id),
                folder_rel: Some(node.rel_path.clone()),
            });
        }
    }
}

fn collect_lookup(nodes: &[FolderTreeNode], map: &mut BTreeMap<u64, FolderTreeNode>) {
    for node in nodes {
        map.insert(node.node_id, node.clone());
        collect_lookup(&node.children, map);
    }
}

fn render_tree_node(
    builder: &mut TreeViewBuilder<'_, u64>,
    node: &FolderTreeNode,
    include_subfolders: bool,
    commands: &mut Vec<StudioCommand>,
) {
    let count = if include_subfolders {
        node.recursive_count
    } else {
        node.direct_count
    };
    let label = format!("{} ({count})", node.name);
    let abs_path = node.abs_path.clone();
    let is_root = node.is_root;

    let node_builder = NodeBuilder::dir(node.node_id)
        .default_open(true)
        .label(label)
        .context_menu(|ui| {
            if ui.button("Import / Rescan Folder").clicked() {
                commands.push(StudioCommand::ImportFolder(abs_path.clone()));
                ui.close();
            }
            if ui.button("Open in OS File Manager").clicked() {
                commands.push(StudioCommand::RevealPath(abs_path.clone()));
                ui.close();
            }
            if ui.button("Copy Folder Path").clicked() {
                commands.push(StudioCommand::CopyFolderPath(abs_path.clone()));
                ui.close();
            }
            if is_root {
                ui.separator();
                if ui.button("Remove Root from Library").clicked() {
                    commands.push(StudioCommand::RemoveLibraryRoot(abs_path.clone()));
                    ui.close();
                }
            }
        });

    let is_open = builder.node(node_builder);
    if is_open {
        for child in &node.children {
            render_tree_node(builder, child, include_subfolders, commands);
        }
    }
    builder.close_dir();
}

fn show_quick_filters(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
    ui.label(RichText::new("QUICK FILTERS").small().strong());
    let mut stacks_only = state.quick_stacks_only;
    if ui.checkbox(&mut stacks_only, "Stacks Only").changed() {
        commands.push(StudioCommand::SetQuickStacksOnly(stacks_only));
    }
    let mut has_notes = state.quick_has_agent_notes;
    if ui.checkbox(&mut has_notes, "Has Agent Notes").changed() {
        commands.push(StudioCommand::SetQuickHasAgentNotes(has_notes));
    }
    let mut unassigned = state.quick_unassigned_or_inbox;
    if ui.checkbox(&mut unassigned, "Unassigned / Inbox").changed() {
        commands.push(StudioCommand::SetQuickUnassignedOrInbox(unassigned));
    }
    let mut over_limit = state.quick_over_max_bytes;
    let mb = state.preferences.youtube_max_bytes as f64 / 1_000_000.0;
    if ui
        .checkbox(&mut over_limit, format!("Over {mb:.1} MB (YouTube)"))
        .changed()
    {
        commands.push(StudioCommand::SetQuickOverMaxBytes(over_limit));
    }
}

fn show_taxonomy_filters(ui: &mut Ui, state: &StudioState, commands: &mut Vec<StudioCommand>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("TAXONOMY").small().strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let is_or = state.tag_match_mode == TagMatchMode::Any;
            if ui.selectable_label(is_or, "OR").clicked() && !is_or {
                commands.push(StudioCommand::SetTagMatchMode(TagMatchMode::Any));
            }
            if ui.selectable_label(!is_or, "AND").clicked() && is_or {
                commands.push(StudioCommand::SetTagMatchMode(TagMatchMode::All));
            }
        });
    });

    show_taxonomy_section(
        ui,
        "States",
        TagNamespace::State,
        &state.taxonomy_counts,
        state,
        commands,
    );
    show_taxonomy_section(
        ui,
        "Collections",
        TagNamespace::Collection,
        &state.taxonomy_counts,
        state,
        commands,
    );
    show_taxonomy_section(
        ui,
        "User Tags",
        TagNamespace::User,
        &state.taxonomy_counts,
        state,
        commands,
    );
}

fn show_taxonomy_section(
    ui: &mut Ui,
    heading: &str,
    namespace: TagNamespace,
    counts: &[TaxonomyCount],
    state: &StudioState,
    commands: &mut Vec<StudioCommand>,
) {
    egui::CollapsingHeader::new(heading)
        .default_open(true)
        .show(ui, |ui| {
            let items: Vec<&TaxonomyCount> =
                counts.iter().filter(|c| c.namespace == namespace).collect();
            if items.is_empty() {
                ui.label(RichText::new("None").weak().small());
                return;
            }
            for item in items {
                let included = state.is_tag_included(namespace, &item.name);
                let excluded = state.is_tag_excluded(namespace, &item.name);
                let prefix = if included {
                    "+ "
                } else if excluded {
                    "- "
                } else {
                    ""
                };
                let mut text = RichText::new(format!("{prefix}{} ({})", item.name, item.count));
                if excluded {
                    text = text.color(Color32::from_rgb(220, 90, 90)).strikethrough();
                } else if included {
                    text = text.strong();
                }

                let resp = ui.selectable_label(included || excluded, text);
                if resp.clicked() {
                    let alt_held = ui.input(|i| i.modifiers.alt);
                    if alt_held {
                        commands.push(StudioCommand::ToggleExcludeTag {
                            namespace,
                            name: item.name.clone(),
                        });
                    } else {
                        commands.push(StudioCommand::ToggleIncludeTag {
                            namespace,
                            name: item.name.clone(),
                        });
                    }
                }
                resp.context_menu(|ui| {
                    if ui.button("Include tag").clicked() {
                        commands.push(StudioCommand::ToggleIncludeTag {
                            namespace,
                            name: item.name.clone(),
                        });
                        ui.close();
                    }
                    if ui.button("Exclude tag").clicked() {
                        commands.push(StudioCommand::ToggleExcludeTag {
                            namespace,
                            name: item.name.clone(),
                        });
                        ui.close();
                    }
                });
            }
        });
}
