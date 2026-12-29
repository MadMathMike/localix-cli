use super::*;

#[test]
fn an_accounts_tokens_are_told_from_api_keys() {
    for token in ["sk-ant-oat01-x", " sk-ant-ort01-x\n", "sk-ant-sid01-x"] {
        assert!(is_token(token), "{token}");
    }
    for key in ["sk-ant-api03-x", "sk-or-v1-x", ""] {
        assert!(!is_token(key), "{key}");
    }
}
