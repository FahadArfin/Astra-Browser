use serde_json::Value;

pub(super) const API: &str = "https://7tv.io/v3/emote-sets/global";
const CHANNEL_API: &str = "https://7tv.io/v3/users/twitch/";

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let channel_id = input.parse::<std::num::NonZeroU64>().ok()?;
    Some(format!("{CHANNEL_API}{channel_id}"))
}

pub(super) fn channel_codes(response: &Value) -> Vec<String> {
    response.get("emote_set").map_or_else(Vec::new, codes)
}

pub(super) fn codes(response: &Value) -> Vec<String> {
    let Some(emotes) = response.get("emotes").and_then(Value::as_array) else {
        return Vec::new();
    };

    // The active name is the alias that viewers type. The canonical name in
    // the optional data object may differ, and one ID can have multiple aliases.
    emotes
        .iter()
        .take(10_000)
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_the_active_alias_even_when_two_entries_share_an_id() {
        let set = json!({
            "emotes": [
                {"id": "one", "name": "FirstAlias", "data": {"name": "Canonical"}},
                {"id": "one", "name": "(SecondAlias)", "data": null},
                {"id": "two", "name": "firstalias"}
            ]
        });

        assert_eq!(codes(&set), ["FirstAlias", "(SecondAlias)", "firstalias"]);
    }

    #[test]
    fn ignores_invalid_entries_and_never_falls_back_to_canonical_names() {
        let set = json!({
            "emotes": [
                {"data": {"name": "CanonicalOnly"}},
                {"name": 123},
                "BareString",
                null,
                {"name": "ValidAlias"}
            ]
        });

        assert_eq!(codes(&set), ["ValidAlias"]);
        assert!(codes(&json!({"emotes": {"name": "NotASet"}})).is_empty());
        assert!(codes(&json!({"status": "Service unavailable"})).is_empty());
    }
}
