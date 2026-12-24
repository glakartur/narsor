//! Small contracts shared by workspace processes.

pub mod cli_error {
    /// A readable command failure with the process exit status to return.
    #[derive(Debug)]
    pub struct CliError {
        pub message: String,
        pub exit_code: i32,
    }

    impl CliError {
        pub fn failure(message: impl Into<String>) -> Self {
            Self {
                message: message.into(),
                exit_code: 1,
            }
        }

        pub fn usage(message: impl Into<String>) -> Self {
            Self {
                message: message.into(),
                exit_code: 2,
            }
        }
    }

    pub type Result<T> = std::result::Result<T, CliError>;
}

pub mod api_error;
pub mod automation_secrets;
pub mod cancel;
pub mod catalog_paths;
pub mod claude_profile;
pub mod component_start;
pub mod config;
pub mod dns_name;
pub mod git;
pub mod home_files;
pub mod kube_access;
pub mod kubernetes_backend;
pub mod masking;
pub mod pkce;
pub mod private_files;
pub mod process_group;
pub mod process_liveness;
pub mod qualified_name;
pub mod run_paths;
pub mod task_image_state;
pub mod task_secrets;
