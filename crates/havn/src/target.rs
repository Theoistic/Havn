//! What a person gives on the command line to get into storage on another
//! server.

use anyhow::Context as _;
use havn_ui_contract::data::target::{Address, Login};

use crate::cli::LoginArgs;

/// The login in `args`, checked as the way into `address`. `None` for a
/// folder on the server.
pub fn login(args: &LoginArgs, address: &Address) -> anyhow::Result<Option<Login>> {
    if !address.is_elsewhere() {
        return Ok(None);
    }
    let secret = match (&args.secret, &args.secret_file) {
        (_, Some(file)) => std::fs::read_to_string(file)
            .with_context(|| format!("cannot read {}", file.display()))?
            // The line end an editor adds is not part of a password.
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
        (Some(secret), None) => secret.clone(),
        (None, None) => String::new(),
    };
    let or_none = |given: &Option<String>| given.clone().unwrap_or_default();
    let login = Login {
        user: or_none(&args.user),
        secret,
        endpoint: or_none(&args.endpoint),
        region: or_none(&args.region),
    };
    if let Some((_, problem)) = login.problem(address) {
        anyhow::bail!(
            "{problem} On the command line that is --user, --secret-file (or HAVN_TARGET_SECRET), --endpoint and --region."
        );
    }
    Ok(Some(login))
}

#[cfg(test)]
mod tests {
    use havn_ui_contract::data::target::parse;

    use super::*;

    #[test]
    fn a_secret_comes_from_a_file_or_the_environment_and_a_missing_one_is_named() {
        let nas = parse("sftp://nas/havn").unwrap();
        let file = std::env::temp_dir().join(format!("havn-secret-{}", std::process::id()));
        std::fs::write(&file, "pass word \r\n").unwrap();
        let mut args = LoginArgs {
            user: Some("havn".into()),
            secret: Some("from the environment".into()),
            ..LoginArgs::default()
        };
        assert_eq!(
            login(&args, &nas).unwrap().unwrap().secret,
            "from the environment"
        );
        args.secret_file = Some(file.clone());
        assert_eq!(login(&args, &nas).unwrap().unwrap().secret, "pass word ");
        std::fs::remove_file(file).unwrap();
        assert!(login(&args, &nas).is_err(), "the file is gone");

        let nothing = LoginArgs::default();
        let error = login(&nothing, &nas).unwrap_err().to_string();
        assert!(error.contains("Give the user") && error.contains("--user"));
        let folder = parse("/mnt/havn").unwrap();
        assert_eq!(login(&nothing, &folder).unwrap(), None);
    }
}
