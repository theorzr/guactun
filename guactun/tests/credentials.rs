use guactun::client::Credentials;


#[test]
fn reads_the_fields_a_provider_hands_back() {

    // OpenID Connect answers in the fragment.
    let openid = Credentials::from_callback_url("https://h/guacamole/#id_token=abc.def&state=s");
    assert_eq!(openid.value("id_token"), Some("abc.def"));
    assert_eq!(openid.value("state"), Some("s"));

    // CAS answers in the query, and SAML hands back its session in either.
    let cas = Credentials::from_callback_url("https://h/guacamole/?ticket=ST-1");
    assert_eq!(cas.value("ticket"), Some("ST-1"));
    let saml = Credentials::from_callback_url("https://h/guacamole/#/?state=s1");
    assert_eq!(saml.value("state"), Some("s1"));

    // Nothing to read, or nothing that is a field.
    assert!(!Credentials::from_callback_url("https://h/guacamole/").has("id_token"));
    assert!(!Credentials::from_callback_url("not a url").has("id_token"));

}

#[test]
fn decodes_values() {

    let credentials = Credentials::from_callback_url("https://h/?a=x%20y+z%C3%A9&b=%zz&c=%2");
    assert_eq!(credentials.value("a"), Some("x y+zé"));

    // What is not an escape is kept as it is.
    assert_eq!(credentials.value("b"), Some("%zz"));
    assert_eq!(credentials.value("c"), Some("%2"));

}

#[test]
fn set_replaces_and_debug_hides_values() {

    let mut credentials = Credentials::password("alice", "hunter2");
    credentials.set("password", "other");
    credentials.merge(Credentials::new().with_field("guac-totp", "123456"));

    assert_eq!(credentials.value("password"), Some("other"));
    assert!(credentials.has("guac-totp"));
    assert_eq!(format!("{credentials:?}"), r#"["username", "password", "guac-totp"]"#);

}
