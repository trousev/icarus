//! Admin screen data: people and groups, loaded when the screen opens.
//!
//! The sidebar list and the detail pane live on opposite sides of the layout, so the state they
//! share belongs to neither of them.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use icarus_core::{GroupSummary, UserSummary};
use js_sys::JsString;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::{JsCast, JsValue};

type PortalCleanup = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

use crate::i18n::{tr, trn, trp};
use crate::icons::{
    ChevronDownIcon, DotsIcon, PencilIcon, PlusIcon, SearchIcon, TrashIcon, UsersIcon, XIcon,
};
use crate::section_header::SectionHeader;

const ACCESS_LEVELS: [&str; 3] = ["guest", "user", "admin"];

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AdminSelection {
    User(String),
    Group(String),
}

/// Where the group menu goes: the numbers the prototype takes from `getBoundingClientRect`.
#[derive(Clone, PartialEq)]
struct Menu {
    group_id: String,
    right: f64,
    top: f64,
    bottom: f64,
}

#[derive(Clone, Copy)]
pub struct AdminController {
    pub users: RwSignal<Vec<UserSummary>>,
    pub groups: RwSignal<Vec<GroupSummary>>,
    pub selection: RwSignal<Option<AdminSelection>>,
    pub query: RwSignal<String>,
    pub error: RwSignal<Option<String>>,
    pub creating_group: RwSignal<bool>,
    /// Called after impersonation starts, so the app can swap the profile and the chats.
    on_identity_change: Callback<()>,
}

impl AdminController {
    /// Loads the users and groups when the admin screen opens; `false` keeps it closed.
    /// `on_identity_change` is called after the panel starts impersonating somebody.
    pub fn new(active: Signal<bool>, on_identity_change: Callback<()>) -> Self {
        let admin = Self {
            users: RwSignal::new(Vec::new()),
            groups: RwSignal::new(Vec::new()),
            selection: RwSignal::new(None),
            query: RwSignal::new(String::new()),
            error: RwSignal::new(None),
            creating_group: RwSignal::new(false),
            on_identity_change,
        };

        Effect::new(move |_| {
            if !active.get() {
                return;
            }
            spawn_local(async move {
                let users = match crate::api::list_users().await {
                    Ok(users) => users,
                    Err(message) => {
                        admin.error.set(Some(message));
                        return;
                    }
                };
                let groups = match crate::api::list_groups().await {
                    Ok(groups) => groups,
                    Err(message) => {
                        admin.error.set(Some(message));
                        return;
                    }
                };
                // The screen may have closed while the request was in flight.
                if !active.get_untracked() {
                    return;
                }
                admin.users.set(users.clone());
                admin.groups.set(sort_groups(groups.clone()));
                admin.selection.update(|current| {
                    let known = match current.as_ref() {
                        Some(AdminSelection::User(id)) => users.iter().any(|user| &user.id == id),
                        Some(AdminSelection::Group(id)) => {
                            groups.iter().any(|group| &group.id == id)
                        }
                        None => false,
                    };
                    if !known {
                        *current = default_selection(&users, &groups);
                    }
                });
            });
        });

        admin
    }

    pub fn select(&self, selection: AdminSelection) {
        self.selection.set(Some(selection));
    }

    pub fn begin_create_group(&self) {
        self.creating_group.set(true);
    }

    pub fn cancel_create_group(&self) {
        self.creating_group.set(false);
    }

    pub fn create_group(&self, name: String) {
        let admin = *self;
        self.run(async move {
            let group = crate::api::create_group(&name).await?;
            let mut next = admin.groups.get_untracked();
            next.push(group.clone());
            admin.groups.set(sort_groups(next));
            admin.selection.set(Some(AdminSelection::Group(group.id)));
            admin.creating_group.set(false);
            Ok(())
        });
    }

    pub fn rename_group(&self, id: String, name: String) {
        let admin = *self;
        self.run(async move {
            let group = crate::api::rename_group(&id, &name).await?;
            let mut next = admin.groups.get_untracked();
            for item in next.iter_mut() {
                if item.id == id {
                    *item = group.clone();
                }
            }
            admin.groups.set(sort_groups(next));
            Ok(())
        });
    }

    pub fn delete_group(&self, id: String) {
        let admin = *self;
        self.run(async move {
            crate::api::delete_group(&id).await?;
            let users = admin.users.get_untracked();
            let next: Vec<GroupSummary> = admin
                .groups
                .get_untracked()
                .into_iter()
                .filter(|group| group.id != id)
                .collect();
            admin.groups.set(next.clone());
            admin.selection.update(|current| {
                let deleting =
                    matches!(current, Some(AdminSelection::Group(selected)) if selected == &id);
                if deleting {
                    *current = default_selection(&users, &next);
                }
            });
            Ok(())
        });
    }

    pub fn add_member(&self, group_id: String, user_id: String) {
        let admin = *self;
        self.run(async move {
            crate::api::add_group_member(&group_id, &user_id).await?;
            admin.groups.update(|groups| {
                for group in groups.iter_mut() {
                    if group.id == group_id {
                        group.member_ids.push(user_id.clone());
                    }
                }
            });
            Ok(())
        });
    }

    pub fn remove_member(&self, group_id: String, user_id: String) {
        let admin = *self;
        self.run(async move {
            crate::api::remove_group_member(&group_id, &user_id).await?;
            admin.groups.update(|groups| {
                for group in groups.iter_mut() {
                    if group.id == group_id {
                        group.member_ids.retain(|id| id != &user_id);
                    }
                }
            });
            Ok(())
        });
    }

    pub fn set_role(&self, user_id: String, role: String) {
        let admin = *self;
        self.run(async move {
            let updated = crate::api::update_user_role(&user_id, &role).await?;
            admin.users.update(|users| {
                for user in users.iter_mut() {
                    if user.id == updated.id {
                        *user = updated.clone();
                    }
                }
            });
            Ok(())
        });
    }

    pub fn impersonate(&self, user_id: String) {
        let admin = *self;
        self.run(async move {
            crate::api::start_impersonation(&user_id).await?;
            admin.on_identity_change.run(());
            Ok(())
        });
    }

    /// Every mutation reports through `error`, like the React controller's `run` wrapper.
    fn run<F>(&self, action: F)
    where
        F: Future<Output = Result<(), String>> + 'static,
    {
        let admin = *self;
        spawn_local(async move {
            match action.await {
                Ok(()) => admin.error.set(None),
                Err(message) => admin.error.set(Some(message)),
            }
        });
    }
}

fn default_selection(users: &[UserSummary], groups: &[GroupSummary]) -> Option<AdminSelection> {
    if let Some(user) = users.first() {
        return Some(AdminSelection::User(user.id.clone()));
    }
    groups
        .first()
        .map(|group| AdminSelection::Group(group.id.clone()))
}

/// `localeCompare(name, 'ru')` from the prototype: the same collation for group names.
fn sort_groups(mut groups: Vec<GroupSummary>) -> Vec<GroupSummary> {
    let locales = js_sys::Array::new();
    locales.push(&JsValue::from("ru"));
    let options = js_sys::Object::new();
    groups.sort_by(|left, right| {
        let ordering = JsString::from(left.name.as_str()).locale_compare(
            right.name.as_str(),
            &locales,
            &options,
        );
        ordering.cmp(&0)
    });
    groups
}

fn matches(haystack: &[&str], query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    haystack.join(" ").to_lowercase().contains(query)
}

fn initials(name: &str) -> String {
    let mut parts = name.split_whitespace();
    let first = parts.next().and_then(|part| part.chars().next());
    let second = parts.next().and_then(|part| part.chars().next());
    match (first, second) {
        (Some(first), Some(second)) => format!("{first}{second}").to_uppercase(),
        (Some(first), None) => first.to_uppercase().to_string(),
        _ => String::new(),
    }
}

fn role_label(role: &str) -> String {
    if role == "admin" {
        tr("Administrator")
    } else if role == "user" {
        tr("User")
    } else {
        tr("Guest")
    }
}

fn user_sub(user: &UserSummary) -> String {
    format!("{} · {}", user.external_id, role_label(&user.role))
}

/// Renders `children` into `<body>` like React's `createPortal(..., document.body)`: the nodes are
/// moved out of the detached host, so no wrapper element stays in the page.
fn portal_to_body<V>(children: impl FnOnce() -> V + 'static) -> impl FnOnce()
where
    V: IntoView + 'static,
{
    let document = crate::js::document();
    let body = document.body().expect("body to exist");
    let host = document.create_element("div").expect("host element");
    let handle = mount_to(
        host.clone().unchecked_into::<web_sys::HtmlElement>(),
        children,
    );
    let mut nodes: Vec<web_sys::Node> = Vec::new();
    while let Some(node) = host.first_child() {
        let _ = body.append_child(&node);
        nodes.push(node);
    }
    move || {
        for node in &nodes {
            let _ = body.remove_child(node);
        }
        drop(handle);
    }
}

#[component]
pub fn AdminNav(admin: AdminController, role: String, on_navigate: Callback<()>) -> impl IntoView {
    let is_admin = role == "admin";
    let users_collapsed = RwSignal::new(false);
    let groups_collapsed = RwSignal::new(false);
    let name = RwSignal::new(String::new());
    let menu = RwSignal::new(None::<Menu>);
    let renaming = RwSignal::new(false);
    let rename_value = RwSignal::new(String::new());

    // A search narrows both lists, so the first toggle clears it instead of collapsing.
    let toggle_section = move |collapsed: RwSignal<bool>| {
        if !admin.query.get_untracked().trim().is_empty() {
            admin.query.set(String::new());
            return;
        }
        collapsed.update(|value| *value = !*value);
    };

    let visible_users = Signal::derive(move || {
        let query = admin.query.get().trim().to_lowercase();
        admin.users.with(|users| {
            users
                .iter()
                .filter(|user| {
                    matches(
                        &[
                            &user.display_name,
                            &user.external_id,
                            &role_label(&user.role),
                        ],
                        &query,
                    )
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    let visible_groups = Signal::derive(move || {
        let query = admin.query.get().trim().to_lowercase();
        admin.groups.with(|groups| {
            groups
                .iter()
                .filter(|group| matches(&[&group.name], &query))
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    // The menu is fixed and lives above the sidebar: outside its stacking context on mobile.
    let mounted_portal: PortalCleanup = Rc::new(RefCell::new(None));
    {
        let mounted_portal = Rc::clone(&mounted_portal);
        Effect::new(move |_| {
            // A portal from the previous run is replaced: the menu either moved or closed.
            if let Some(cleanup) = mounted_portal.borrow_mut().take() {
                cleanup();
            }
            let Some(value) = menu.get() else {
                return;
            };
            let Some(group) = admin
                .groups
                .get_untracked()
                .into_iter()
                .find(|group| group.id == value.group_id)
            else {
                return;
            };
            let style = if value.bottom < value.top {
                format!("right:{}px;bottom:{}px", value.right, value.bottom)
            } else {
                format!("right:{}px;top:{}px", value.right, value.top)
            };
            let cleanup = untrack(|| {
                portal_to_body(move || {
                    menu_portal(admin, group, style, menu, renaming, rename_value)
                })
            });
            let cleanup: Box<dyn FnOnce()> = Box::new(cleanup);
            *mounted_portal.borrow_mut() = Some(cleanup);
        });
    }

    view! {
        <div class="admin-search">
            <span class="admin-search-icon" aria-hidden="true">
                <SearchIcon />
            </span>
            <input
                type="search"
                prop:value=move || admin.query.get()
                placeholder=move || tr("Search users and groups")
                aria-label=move || tr("Search users and groups")
                autocomplete="off"
                spellcheck="false"
                on:input=move |event| admin.query.set(event_target_value(&event))
            />
            {move || (!admin.query.get().is_empty()).then(|| view! {
                <button
                    class="admin-search-clear"
                    type="button"
                    aria-label=move || tr("Clear search")
                    on:click=move |_| admin.query.set(String::new())
                >
                    <XIcon />
                </button>
            })}
        </div>

        <nav class="chat-nav admin-nav" aria-label=move || tr("Users and groups")>
            {move || view! {
                <SectionHeader
                    label=tr("Users")
                    collapsed=admin.query.get().trim().is_empty() && users_collapsed.get()
                    on_toggle=Callback::new(move |_| toggle_section(users_collapsed))
                />
            }}
            {move || -> Option<AnyView> {
                let searching = !admin.query.get().trim().is_empty();
                if !searching && users_collapsed.get() {
                    return None;
                }
                let users = visible_users.get();
                if users.is_empty() {
                    let label = if searching { tr("No users found") } else { tr("No users yet") };
                    return Some(
                        view! { <div class="folder-empty">{label}</div> }.into_any(),
                    );
                }
                Some(
                    users
                        .into_iter()
                        .map(|user| user_row(admin, user, on_navigate))
                        .collect_view()
                        .into_any(),
                )
            }}
            {move || view! {
                <SectionHeader
                    label=tr("Groups")
                    collapsed=admin.query.get().trim().is_empty() && groups_collapsed.get()
                    on_toggle=Callback::new(move |_| toggle_section(groups_collapsed))
                />
            }}
            {move || -> Option<AnyView> {
                let searching = !admin.query.get().trim().is_empty();
                if !searching && groups_collapsed.get() {
                    return None;
                }
                let groups = visible_groups.get();
                let mut pieces: Vec<AnyView> = Vec::new();
                if !searching && is_admin {
                    if admin.creating_group.get() {
                        pieces.push(create_group_form(admin, name).into_any());
                    } else {
                        pieces.push(add_group_button(admin).into_any());
                    }
                }
                if groups.is_empty() {
                    let label = if searching { tr("No groups found") } else { tr("No groups yet") };
                    pieces.push(
                        view! { <div class="folder-empty">{label}</div> }.into_any(),
                    );
                } else {
                    for group in groups {
                        pieces.push(group_row(admin, group, is_admin, menu, renaming, on_navigate));
                    }
                }
                Some(pieces.into_any())
            }}
        </nav>
    }
}

fn user_row(admin: AdminController, user: UserSummary, on_navigate: Callback<()>) -> AnyView {
    let id = user.id.clone();
    let for_class = user.id.clone();
    let for_aria = user.id.clone();
    let display_name = user.display_name.clone();
    let avatar = initials(&user.display_name);

    let class = move || {
        let active = admin.selection.with(|current| {
            matches!(current, Some(AdminSelection::User(selected)) if selected == &for_class)
        });
        if active {
            "admin-row active"
        } else {
            "admin-row"
        }
    };
    let aria_current = move || {
        admin
            .selection
            .with(|current| {
                matches!(current, Some(AdminSelection::User(selected)) if selected == &for_aria)
            })
            .then_some("true")
    };

    view! {
        <button
            class=class
            type="button"
            aria-current=aria_current
            on:click=move |_| {
                admin.select(AdminSelection::User(id.clone()));
                on_navigate.run(());
            }
        >
            <span class="admin-avatar" aria-hidden="true">
                {avatar}
            </span>
            <span class="admin-row-text">
                <span class="admin-row-name">{display_name}</span>
                <span class="admin-row-sub">{move || user_sub(&user)}</span>
            </span>
        </button>
    }
    .into_any()
}

fn group_row(
    admin: AdminController,
    group: GroupSummary,
    is_admin: bool,
    menu: RwSignal<Option<Menu>>,
    renaming: RwSignal<bool>,
    on_navigate: Callback<()>,
) -> AnyView {
    let id = group.id.clone();
    let display_name = group.name.clone();
    let for_label = group.name.clone();
    let member_count = group.member_ids.len();
    let for_class = group.id.clone();
    let for_aria = group.id.clone();
    let for_wrap = group.id.clone();
    let for_expanded = group.id.clone();
    let for_menu = group.id.clone();

    let class = move || {
        let active = admin.selection.with(|current| {
            matches!(current, Some(AdminSelection::Group(selected)) if selected == &for_class)
        });
        if active {
            "admin-row active"
        } else {
            "admin-row"
        }
    };
    let aria_current = move || {
        admin
            .selection
            .with(|current| {
                matches!(current, Some(AdminSelection::Group(selected)) if selected == &for_aria)
            })
            .then_some("true")
    };
    let wrap_class = move || {
        let open = menu.with(|value| {
            value
                .as_ref()
                .map(|value| value.group_id == for_wrap)
                .unwrap_or(false)
        });
        if open {
            "admin-row-wrap menu-open"
        } else {
            "admin-row-wrap"
        }
    };
    let expanded = move || {
        menu.with(|value| {
            value
                .as_ref()
                .map(|value| value.group_id == for_expanded)
                .unwrap_or(false)
        })
        .to_string()
    };
    // Leptos delegates events, so `currentTarget` is not the button; the ref is.
    let more_button = NodeRef::<leptos::html::Button>::new();
    let on_more = move |event: web_sys::MouseEvent| {
        event.stop_propagation();
        let same = menu.with(|value| {
            value
                .as_ref()
                .map(|value| value.group_id == for_menu)
                .unwrap_or(false)
        });
        if same {
            menu.set(None);
            return;
        }
        let Some(button) = more_button.get() else {
            return;
        };
        let rect = button.get_bounding_client_rect();
        let window = crate::js::window();
        let width = window
            .inner_width()
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);
        let height = window
            .inner_height()
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);
        menu.set(Some(Menu {
            group_id: for_menu.clone(),
            right: f64::max(8.0, width - rect.right()),
            top: rect.bottom() + 6.0,
            bottom: height - rect.top() + 6.0,
        }));
        renaming.set(false);
    };

    view! {
        <div class=wrap_class>
            <button
                class=class
                type="button"
                aria-current=aria_current
                on:click=move |_| {
                    admin.select(AdminSelection::Group(id.clone()));
                    on_navigate.run(());
                }
            >
                <span class="admin-avatar is-group" aria-hidden="true">
                    <UsersIcon />
                </span>
                <span class="admin-row-text">
                    <span class="admin-row-name">{display_name}</span>
                    <span class="admin-row-sub">
                        {move || trn("{count} member", "{count} members", member_count)}
                    </span>
                </span>
            </button>
            {is_admin.then(|| view! {
                <button
                    class="admin-more"
                    type="button"
                    aria-label=move || trp("Group actions: {name}", &[("name", for_label.as_str())])
                    aria-haspopup="menu"
                    aria-expanded=expanded
                    node_ref=more_button
                    on:click=on_more
                >
                    <DotsIcon />
                </button>
            })}
        </div>
    }
    .into_any()
}

fn add_group_button(admin: AdminController) -> impl IntoView {
    view! {
        <button
            class="admin-add-group"
            type="button"
            on:click=move |_| admin.begin_create_group()
        >
            <PlusIcon />
            <span>{move || tr("Add a group")}</span>
        </button>
    }
}

fn create_group_form(admin: AdminController, name: RwSignal<String>) -> impl IntoView {
    // The prototype's `autoFocus`: React focuses the field when it appears.
    let input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if let Some(input) = input.get() {
            let _ = input.focus();
        }
    });

    view! {
        <form
            class="admin-group-create"
            on:submit=move |event| {
                event.prevent_default();
                let clean = name.get_untracked().trim().to_owned();
                if clean.is_empty() {
                    return;
                }
                name.set(String::new());
                admin.create_group(clean);
            }
        >
            <input
                type="text"
                prop:value=move || name.get()
                placeholder=move || tr("Group name")
                aria-label=move || tr("New group name")
                maxlength="60"
                node_ref=input
                on:input=move |event| name.set(event_target_value(&event))
                on:keydown=move |event| {
                    if event.key() != "Escape" {
                        return;
                    }
                    event.stop_propagation();
                    name.set(String::new());
                    admin.cancel_create_group();
                }
            />
            <button type="submit">{move || tr("Create")}</button>
        </form>
    }
}

fn menu_portal(
    admin: AdminController,
    group: GroupSummary,
    style: String,
    menu: RwSignal<Option<Menu>>,
    renaming: RwSignal<bool>,
    rename_value: RwSignal<String>,
) -> impl IntoView {
    let group_id = group.id;
    let group_name = group.name;
    let label = group_name.clone();
    let for_rename = group_name.clone();
    let for_rename_form = group_id.clone();
    let for_delete = group_id;

    // The prototype's `autoFocus`: React focuses the field when it appears.
    let rename_input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if let Some(input) = rename_input.get() {
            let _ = input.focus();
        }
    });

    let close = move || {
        menu.set(None);
        renaming.set(false);
    };

    view! {
        <div class="chat-menu-scrim" on:click=move |_| close()></div>
        <div
            class="chat-menu"
            role="menu"
            aria-label=move || trp("Group actions: {name}", &[("name", label.as_str())])
            style=style
        >
            {move || {
                if renaming.get() {
                    let group_id = for_rename_form.clone();
                    view! {
                        <form
                            class="chat-rename"
                            on:submit=move |event| {
                                event.prevent_default();
                                let clean = rename_value.get_untracked().trim().to_owned();
                                if clean.is_empty() {
                                    return;
                                }
                                close();
                                admin.rename_group(group_id.clone(), clean);
                            }
                        >
                            <input
                                type="text"
                                prop:value=move || rename_value.get()
                                maxlength="60"
                                aria-label=move || tr("New name")
                                node_ref=rename_input
                                on:input=move |event| rename_value.set(event_target_value(&event))
                            />
                            <button type="submit">{move || tr("Save")}</button>
                        </form>
                    }
                    .into_any()
                } else {
                    let name = for_rename.clone();
                    let id = for_delete.clone();
                    view! {
                        <button
                            class="chat-menu-item"
                            type="button"
                            role="menuitem"
                            on:click=move |_| {
                                rename_value.set(name.clone());
                                renaming.set(true);
                            }
                        >
                            <PencilIcon />
                            <span class="chat-menu-label">{move || tr("Rename")}</span>
                        </button>
                        <button
                            class="chat-menu-item"
                            type="button"
                            role="menuitem"
                            on:click=move |_| {
                                close();
                                admin.delete_group(id.clone());
                            }
                        >
                            <TrashIcon />
                            <span class="chat-menu-label">{move || tr("Delete group")}</span>
                        </button>
                    }
                    .into_any()
                }
            }}
        </div>
    }
}

#[component]
pub fn AdminDetail(admin: AdminController, role: String) -> impl IntoView {
    let is_admin = role == "admin";

    view! {
        <div class="admin" id="adminView">
            <div class="admin-inner">
                <p class="admin-kicker">{move || tr("Users and groups")}</p>
                {move || admin.error.get().map(|message| view! {
                    <p class="admin-error" role="alert">{message}</p>
                })}
                {move || match admin.selection.get() {
                    Some(AdminSelection::Group(id)) => view! {
                        <GroupPanel admin=admin group_id=id can_manage=is_admin />
                    }
                    .into_any(),
                    Some(AdminSelection::User(id)) => view! {
                        <UserPanel admin=admin user_id=id is_admin=is_admin />
                    }
                    .into_any(),
                    None => view! {
                        <p class="admin-empty">{move || tr("Select a user or a group.")}</p>
                    }
                    .into_any(),
                }}
            </div>
        </div>
    }
}

#[component]
fn GroupPanel(admin: AdminController, group_id: String, can_manage: bool) -> impl IntoView {
    let id = group_id.clone();
    let group = Signal::derive(move || {
        admin
            .groups
            .with(|groups| groups.iter().find(|group| group.id == id).cloned())
    });
    // A memo, so the panel is only rebuilt when the group really disappears.
    let exists = Memo::new(move |_| group.with(|group| group.is_some()));
    let name = Signal::derive(move || {
        group.with(|group| {
            group
                .as_ref()
                .map(|group| group.name.clone())
                .unwrap_or_default()
        })
    });
    let member_ids = Signal::derive(move || {
        group.with(|group| {
            group
                .as_ref()
                .map(|group| group.member_ids.clone())
                .unwrap_or_default()
        })
    });
    let members = Signal::derive(move || {
        let ids = member_ids.get();
        admin.users.with(|users| {
            ids.iter()
                .filter_map(|id| users.iter().find(|user| &user.id == id).cloned())
                .collect::<Vec<_>>()
        })
    });
    // A memo, so the picker keeps its state while only the member list changes.
    let candidates_empty = Memo::new(move |_| {
        let ids = member_ids.get();
        admin
            .users
            .with(|users| users.iter().all(|user| ids.contains(&user.id)))
    });

    view! {
        {move || -> Option<AnyView> {
            if !exists.get() {
                return Some(
                    view! { <p class="admin-empty">{move || tr("Select a user or a group.")}</p> }
                        .into_any(),
                );
            }
            let for_members = group_id.clone();
            let for_picker = group_id.clone();
            Some(
                view! {
                    <header class="admin-head">
                        <span class="admin-avatar-lg is-group" aria-hidden="true">
                            <UsersIcon />
                        </span>
                        <div class="admin-head-text">
                            <h1>{move || name.get()}</h1>
                            <p class="admin-head-meta">
                                {move || trn("{count} member", "{count} members", members.get().len())}
                            </p>
                        </div>
                    </header>

                    <section class="admin-block">
                        <h2 class="admin-label">{move || tr("Members")}</h2>
                        <div class="member-list">
                            {move || {
                                let members = members.get();
                                if members.is_empty() {
                                    view! {
                                        <div class="member-empty">
                                            {move || tr("No members in the group yet.")}
                                        </div>
                                    }
                                    .into_any()
                                } else {
                                    members
                                        .into_iter()
                                        .map(|member| {
                                            member_row(admin, for_members.clone(), member, can_manage)
                                        })
                                        .collect_view()
                                        .into_any()
                                }
                            }}
                        </div>
                        {move || {
                            (can_manage && !candidates_empty.get()).then(|| view! {
                                <div class="member-add">
                                    <label class="member-add-label" for="memberPicker">
                                        {move || tr("Add a member")}
                                    </label>
                                    <UserPicker
                                        admin=admin
                                        group_id=for_picker.clone()
                                        id="memberPicker"
                                    />
                                </div>
                            })
                        }}
                    </section>
                }
                .into_any(),
            )
        }}
    }
}

fn member_row(
    admin: AdminController,
    group_id: String,
    member: UserSummary,
    can_manage: bool,
) -> AnyView {
    let member_id = member.id.clone();
    let for_label = member.display_name.clone();
    let avatar = initials(&member.display_name);
    let display_name = member.display_name.clone();

    view! {
        <div class="member-row">
            <span class="admin-avatar" aria-hidden="true">
                {avatar}
            </span>
            <span class="admin-row-text">
                <span class="admin-row-name">{display_name}</span>
                <span class="admin-row-sub">{move || user_sub(&member)}</span>
            </span>
            {can_manage.then(|| view! {
                <button
                    class="member-remove"
                    type="button"
                    aria-label=move || trp("Remove {name} from the group", &[("name", for_label.as_str())])
                    on:click=move |_| admin.remove_member(group_id.clone(), member_id.clone())
                >
                    <XIcon />
                </button>
            })}
        </div>
    }
    .into_any()
}

#[component]
fn UserPanel(admin: AdminController, user_id: String, is_admin: bool) -> impl IntoView {
    let selected = user_id.clone();
    let user = Signal::derive(move || {
        admin
            .users
            .with(|users| users.iter().find(|user| user.id == selected).cloned())
    });
    // A memo, so the panel is only rebuilt when the person really disappears.
    let exists = Memo::new(move |_| user.with(|user| user.is_some()));
    let name = Signal::derive(move || {
        user.with(|user| {
            user.as_ref()
                .map(|user| user.display_name.clone())
                .unwrap_or_default()
        })
    });
    let sub =
        Signal::derive(move || user.with(|user| user.as_ref().map(user_sub).unwrap_or_default()));
    let level = Signal::derive(move || {
        user.with(|user| {
            user.as_ref()
                .map(|user| user.role.clone())
                .unwrap_or_default()
        })
    });
    let for_groups = user_id.clone();
    let groups = Signal::derive(move || {
        admin.groups.with(|groups| {
            groups
                .iter()
                .filter(|group| group.member_ids.contains(&for_groups))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let for_impersonate = user_id.clone();

    view! {
        {move || -> Option<AnyView> {
            if !exists.get() {
                return Some(
                    view! { <p class="admin-empty">{move || tr("Select a user or a group.")}</p> }
                        .into_any(),
                );
            }
            let for_impersonate = for_impersonate.clone();
            let segmented = ACCESS_LEVELS
                .into_iter()
                .map(|value| {
                    let for_pressed = value;
                    let for_class = value;
                    let for_click = value;
                    let for_label = value;
                    let id = user_id.clone();
                    let class = move || {
                        if level.get() == for_class {
                            "segmented-btn is-on"
                        } else {
                            "segmented-btn"
                        }
                    };
                    let pressed = move || (level.get() == for_pressed).to_string();
                    view! {
                        <button
                            class=class
                            type="button"
                            aria-pressed=pressed
                            on:click=move |_| {
                                if level.get_untracked() != for_click {
                                    admin.set_role(id.clone(), for_click.to_owned());
                                }
                            }
                        >
                            {move || role_label(for_label)}
                        </button>
                    }
                })
                .collect_view();
            Some(
                view! {
                    <header class="admin-head">
                        <span class="admin-avatar-lg" aria-hidden="true">
                            {move || initials(&name.get())}
                        </span>
                        <div class="admin-head-text">
                            <h1>{move || name.get()}</h1>
                            <p class="admin-head-meta">{move || sub.get()}</p>
                        </div>
                        {is_admin.then(|| view! {
                            <button
                                class="admin-impersonate"
                                type="button"
                                on:click=move |_| admin.impersonate(for_impersonate.clone())
                            >
                                {move || tr("Impersonate")}
                            </button>
                        })}
                    </header>

                    {is_admin.then(|| view! {
                        <section class="admin-block">
                            <h2 class="admin-label">{move || tr("Access level")}</h2>
                            <p class="admin-hint">
                                {move || tr("Controls what the user can do in Icarus.")}
                            </p>
                            <div class="segmented" role="group" aria-label=move || tr("Access level")>
                                {segmented}
                            </div>
                        </section>
                    })}

                    <section class="admin-block">
                        <h2 class="admin-label">{move || tr("Groups")}</h2>
                        <div class="member-list">
                            {move || {
                                let groups = groups.get();
                                if groups.is_empty() {
                                    view! {
                                        <div class="member-empty">{move || tr("Not in any groups.")}</div>
                                    }
                                    .into_any()
                                } else {
                                    groups
                                        .into_iter()
                                        .map(|group| {
                                            let id = group.id.clone();
                                            view! {
                                                <button
                                                    class="member-row member-row-link"
                                                    type="button"
                                                    on:click=move |_| admin.select(AdminSelection::Group(id.clone()))
                                                >
                                                    <span class="admin-avatar is-group" aria-hidden="true">
                                                        <UsersIcon />
                                                    </span>
                                                    <span class="admin-row-text">
                                                        <span class="admin-row-name">{group.name}</span>
                                                        <span class="admin-row-sub">
                                                            {move || trn("{count} member", "{count} members", group.member_ids.len())}
                                                        </span>
                                                    </span>
                                                </button>
                                            }
                                            .into_any()
                                        })
                                        .collect_view()
                                        .into_any()
                                }
                            }}
                        </div>
                    </section>
                }
                .into_any(),
            )
        }}
    }
}

#[component]
fn UserPicker(admin: AdminController, group_id: String, id: &'static str) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let open = RwSignal::new(false);

    let for_candidates = group_id.clone();
    let candidates = Signal::derive(move || {
        let member_ids = admin.groups.with(|groups| {
            groups
                .iter()
                .find(|group| group.id == for_candidates)
                .map(|group| group.member_ids.clone())
                .unwrap_or_default()
        });
        admin.users.with(|users| {
            users
                .iter()
                .filter(|user| !member_ids.contains(&user.id))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let found = Signal::derive(move || {
        let query = query.get().trim().to_lowercase();
        candidates.with(|users| {
            users
                .iter()
                .filter(|user| matches(&[&user.display_name, &user.external_id], &query))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let for_pick = group_id;

    view! {
        <div class=move || if open.get() { "combo is-open" } else { "combo" }>
            <div class="combo-control">
                <span class="combo-search-icon" aria-hidden="true">
                    <SearchIcon />
                </span>
                <input
                    class="combo-input"
                    id=id
                    type="text"
                    role="combobox"
                    aria-expanded=move || open.get().to_string()
                    aria-autocomplete="list"
                    placeholder=move || tr("Find a user…")
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || query.get()
                    on:focus=move |_| open.set(true)
                    on:blur=move |_| open.set(false)
                    on:input=move |event| {
                        query.set(event_target_value(&event));
                        open.set(true);
                    }
                    on:keydown=move |event| {
                        if event.key() == "Escape" {
                            open.set(false);
                        }
                    }
                />
                <span class="combo-chevron" aria-hidden="true">
                    <ChevronDownIcon />
                </span>
            </div>
            {move || open.get().then(|| {
                let found = found.get();
                view! {
                    <div class="combo-menu" role="listbox">
                        {if found.is_empty() {
                            view! {
                                <div class="combo-empty">{move || tr("No users found")}</div>
                            }
                            .into_any()
                        } else {
                            found
                                .into_iter()
                                .map(|user| {
                                    let user_id = user.id.clone();
                                    let avatar = initials(&user.display_name);
                                    let display_name = user.display_name.clone();
                                    let group_id = for_pick.clone();
                                    view! {
                                        <button
                                            class="combo-option"
                                            type="button"
                                            role="option"
                                            on:mousedown=move |event| event.prevent_default()
                                            on:click=move |_| {
                                                admin.add_member(group_id.clone(), user_id.clone());
                                                query.set(String::new());
                                                open.set(false);
                                            }
                                        >
                                            <span class="admin-avatar" aria-hidden="true">
                                                {avatar}
                                            </span>
                                            <span class="combo-option-text">
                                                <span class="combo-option-name">{display_name}</span>
                                                <span class="combo-option-sub">
                                                    {move || user_sub(&user)}
                                                </span>
                                            </span>
                                        </button>
                                    }
                                    .into_any()
                                })
                                .collect_view()
                                .into_any()
                        }}
                    </div>
                }
            })}
        </div>
    }
}
