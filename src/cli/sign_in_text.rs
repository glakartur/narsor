//! What a sign-in tells the person: the login functions of
//! [`super::remote`] hand a [`SignInNotice`] to their caller, and
//! `narsor-cli auth login` prints it with [`terminal_text`]. The terminal
//! interface draws the same notice in its own sign-in window.

/// What the person must do to go on with a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInNotice {
    /// Open `url` in a browser (authorization code with PKCE); the login
    /// waits for the redirect.
    Browser {
        url: String,
        /// Whether the identity provider also offers a device code.
        device_offered: bool,
        /// Whether this is an SSH session without a display, where the
        /// browser must reach the redirect on this host.
        remote: bool,
    },
    /// Open `uri` and enter `code` (the device code flow); the login polls.
    Device {
        uri: String,
        /// The address that carries the code already, when the provider
        /// gives one.
        complete: Option<String>,
        code: String,
    },
    /// Open the gateway's `url`; the gateway brings the code back to the
    /// loopback redirect.
    Gateway { url: String },
}

/// The lines `narsor-cli auth login` prints on stderr for `notice`.
pub fn terminal_text(notice: &SignInNotice) -> String {
    match notice {
        SignInNotice::Browser { url, remote, .. } => {
            let mut text = format!("Open this URL to sign in:\n{url}");
            if *remote {
                text.push_str(
                    "\nYou are on SSH without a display and the identity provider offers no \
                     device code: the browser must reach the redirect on this host. Set a fixed \
                     port with --redirect-uri http://127.0.0.1:8400/callback (also registered at \
                     the provider) and forward it with ssh -L 8400:127.0.0.1:8400, or open the \
                     URL in a browser on this host.",
                );
            }
            text
        }
        SignInNotice::Device {
            uri,
            complete: Some(complete),
            code,
        } => format!("Open {complete} to sign in, or open {uri} and enter the code {code}."),
        SignInNotice::Device {
            uri,
            complete: None,
            code,
        } => format!("Open {uri} and enter the code {code} to sign in."),
        SignInNotice::Gateway { url } => format!(
            "Open this URL to sign in:\n{url}\nIf the browser is on another computer, start again \
             with --device."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_text_is_what_auth_login_printed() {
        let browser = |remote| SignInNotice::Browser {
            url: "https://id.example/authorize?x=1".into(),
            device_offered: false,
            remote,
        };
        let cases = [
            (
                browser(false),
                "Open this URL to sign in:\nhttps://id.example/authorize?x=1".to_string(),
            ),
            (
                browser(true),
                "Open this URL to sign in:\nhttps://id.example/authorize?x=1\nYou are on SSH \
                 without a display and the identity provider offers no device code: the browser \
                 must reach the redirect on this host. Set a fixed port with --redirect-uri \
                 http://127.0.0.1:8400/callback (also registered at the provider) and forward it \
                 with ssh -L 8400:127.0.0.1:8400, or open the URL in a browser on this host."
                    .to_string(),
            ),
            (
                SignInNotice::Device {
                    uri: "https://id.example/device".into(),
                    complete: Some("https://id.example/device?c=AB-CD".into()),
                    code: "AB-CD".into(),
                },
                "Open https://id.example/device?c=AB-CD to sign in, or open \
                 https://id.example/device and enter the code AB-CD."
                    .to_string(),
            ),
            (
                SignInNotice::Device {
                    uri: "https://id.example/device".into(),
                    complete: None,
                    code: "AB-CD".into(),
                },
                "Open https://id.example/device and enter the code AB-CD to sign in.".to_string(),
            ),
            (
                SignInNotice::Gateway {
                    url: "https://login.example/start".into(),
                },
                "Open this URL to sign in:\nhttps://login.example/start\nIf the browser is on \
                 another computer, start again with --device."
                    .to_string(),
            ),
        ];
        for (notice, expected) in cases {
            assert_eq!(terminal_text(&notice), expected, "{notice:?}");
        }
    }
}
