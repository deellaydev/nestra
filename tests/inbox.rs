// inbox::append после add_switch: действие y не должно пережить дописывание (один тест — свой процесс, свои XDG_*).
use nest::inbox;

#[test]
fn append_drops_switch_action_keeps_unknown() {
    let base = std::env::temp_dir().join(format!("nest-inbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::env::set_var("XDG_DATA_HOME", base.join("data"));
    inbox::add_switch("ws1", "лимит", "лимит на A, есть B", "B");
    assert_eq!(inbox::all()[0].switch, Some(("ws1".into(), "B".into())));
    let f = std::fs::read_dir(nest::util::data_dir().join("inbox")).unwrap().next().unwrap().unwrap().path();
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    v["future"] = serde_json::json!(7);
    std::fs::write(&f, v.to_string()).unwrap();
    inbox::append("ws1", "лимит", "других аккаунтов с запасом нет");
    let all = inbox::all();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].switch, None, "y больше не переключает");
    assert!(all[0].text.contains("запасом нет"));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    assert_eq!(v["future"], 7);
    let _ = std::fs::remove_dir_all(&base);
}
