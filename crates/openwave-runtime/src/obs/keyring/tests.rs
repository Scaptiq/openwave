use super::*;

#[test]
fn account_identity_is_exact_and_port_specific() {
    let account = Account::new(4455).unwrap();
    let mut attributes: HashMap<String, String> = account
        .query()
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    assert!(!account.owns(&attributes));
    attributes.insert("xdg:schema".into(), SCHEMA.into());
    assert!(account.owns(&attributes));
    attributes.insert("port".into(), "4456".into());
    assert!(!account.owns(&attributes));
    attributes.insert("port".into(), "4455".into());
    attributes.insert("another-owner".into(), "foreign".into());
    assert!(!account.owns(&attributes));
    assert_eq!(Account::new(0).err().unwrap().code, ErrorCode::Invalid);
    assert!(Account::new(65535).is_ok());
}

#[test]
fn ambiguous_credentials_and_invalid_secrets_fail_closed() {
    assert!(check_matches(0, true).is_ok());
    assert!(check_matches(1, true).is_ok());
    assert_eq!(
        check_matches(2, true).unwrap_err().code,
        ErrorCode::Identity
    );
    assert_eq!(
        check_matches(1, false).unwrap_err().code,
        ErrorCode::Identity
    );
    assert!(validate_password("").is_ok());
    assert!(validate_password("password\0suffix").is_err());
    assert!(validate_password(&"a".repeat(MAX_PASSWORD_BYTES)).is_ok());
    assert!(validate_password(&"a".repeat(MAX_PASSWORD_BYTES + 1)).is_err());
}

#[test]
fn cancelled_operations_do_not_contact_a_keyring() {
    let cancel = Arc::new(AtomicBool::new(true));
    assert_eq!(
        lookup(4455, cancel.clone()).unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(
        store(4455, "test-only", cancel.clone()).unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(delete(4455, cancel).unwrap_err().code, ErrorCode::Cancelled);
}

// Every wire test runs in a separate process against a bus which has NO service
// activation directories. Neither GIO's cached bus nor the user's real wallet can
// be reached. The only provider is the in-process mock below; it intentionally
// supports no encryption so we can prove rejection before any secret transfer.
#[cfg(target_os = "linux")]
mod private_bus;
