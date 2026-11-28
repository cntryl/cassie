use url::Url;

#[doc(hidden)]
#[must_use]
pub fn valid_kubernetes_issuer(issuer: &str) -> bool {
    issuer.starts_with("https://")
        && issuer.len() <= 1_000
        && !issuer.chars().any(char::is_whitespace)
        && Url::parse(issuer).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

#[doc(hidden)]
#[must_use]
pub fn kubernetes_service_account(subject: &str) -> Option<(&str, &str)> {
    let (namespace, name) = subject
        .strip_prefix("system:serviceaccount:")?
        .split_once(':')?;
    if namespace.len() > 63
        || !dns_label(namespace)
        || name.len() > 253
        || !name.split('.').all(dns_label)
    {
        return None;
    }
    Some((namespace, name))
}

fn dns_label(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
