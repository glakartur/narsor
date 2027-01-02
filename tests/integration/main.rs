//! The single integration-test crate of the `narsor` package.
//!
//! Every file in this directory is a module of this crate, so a new test file
//! only runs once it is declared here. Modules run concurrently in one
//! process: they must not share process-global state (`set_var`,
//! `set_current_dir`, fixed ports) and must use temporary directories and
//! ephemeral ports. Tests that spawn the built binaries or `cargo` do not
//! belong here.
//!
//! Shared helpers live in the `*_support` modules and are used as
//! `crate::<name>_support`.

mod automation_support;
#[macro_use]
mod backend_contract_support;
mod engine_support;
mod environment_support;
mod gate_support;
mod gateway_login;
mod kubernetes_support;
mod oidc_issuer_support;
mod task_app_support;

mod actions_agent;
mod actions_human;
mod actions_script;
mod agent_harness_selection;
mod api_client_failures;
mod auth_login;
mod automations_catalog;
mod backend_contract;
mod backend_removal_compat;
mod bootstrap_enrollment;
mod branches;
mod builtin_workflows;
mod catalog_sets;
mod catalogue_approval;
mod catalogue_images;
mod catalogue_validation;
mod catalogue_versions;
mod claude_code_classification;
mod cli_catalog;
mod cli_conductor;
mod cli_control_text;
mod cli_conversation_text;
mod cli_english_sweep;
mod cli_execution_reads;
mod cli_force_archive;
mod cli_queue;
mod cli_secret;
mod cli_task_create;
mod cli_task_egress;
mod cli_task_text;
mod conductor_chat;
mod conductor_decision;
mod conductor_failure;
mod conductor_invoke;
mod conductor_label;
mod conductor_repos;
mod conductor_store;
mod conductor_title;
mod config_cascade;
mod config_file;
mod config_resolve;
mod config_show;
mod controller_supervision;
mod conversation_store;
mod deploy_manifests;
mod docs_links;
mod engine_decision_human;
mod engine_recovery;
mod engine_step_context;
mod engine_unified_schema;
mod environment;
mod frozen_task;
mod harness_profile_edit;
mod harness_run;
mod internal_status;
mod kubernetes_adapter;
mod kubernetes_secrets;
mod launch_spec_contract;
mod observers_decide;
mod observers_effects;
mod observers_examples;
mod observers_queue_entries;
mod observers_schedule;
mod observers_store;
mod observers_worker;
mod orchestration;
mod persistence;
mod profile_step_flow;
mod queue_hooks;
mod refresh_environment;
mod registry;
mod schema_loading;
mod secret_leak;
mod secret_store;
mod server_config;
mod server_listeners;
mod set_editor;
mod state_ownership;
mod step_profile_flow;
mod task_archive;
mod task_clone;
mod task_edits;
mod task_egress_settings;
mod task_history;
mod task_image_publish;
mod task_labels;
mod task_store_conversion;
mod task_workspaces;
mod template;
mod timeline;
mod tui_background;
mod tui_conversation;
mod tui_english_sweep;
mod tui_form;
mod tui_mouse;
mod tui_panel;
mod tui_problems;
mod tui_queues;
mod tui_render;
mod tui_set_editor;
mod tui_sign_in;
mod tui_state;
mod tui_terminal_restore;
mod validation;
mod web_ui;
mod workflows;
