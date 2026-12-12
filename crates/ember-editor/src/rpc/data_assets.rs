//! JSON-RPC methods of data assets (`data.*`): the structs that can be
//! their schema, creating one, reading it with its schema and setting
//! fields by type. Kept in its own table like [`super::debug`]; `rpc.methods`
//! and `docs/rpc.md` list it with the others.

use std::collections::BTreeMap;

use ember_runtime::core::data_asset::DataValue;
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::data_assets::fields_json;
use crate::core::{EditorCore, EditorError};

/// Most fields one `data.set` call may change.
const MAX_FIELDS: usize = 256;

/// The data asset methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "data.schemas",
        params: "",
        doc: "The structs of the project's game scripts that data assets can follow (no entities or functions in them): {schemas: [{script, name, fields: [{name, type, asset?, default, variants?|fields?|element?}]}]}.",
    },
    MethodDoc {
        name: "data.create",
        params: "path: string (.data.ron), script: string, schema: string",
        doc: "Create a data asset of struct `schema` declared in `script`, every field at its default. Refuses an existing file. Returns {path}.",
    },
    MethodDoc {
        name: "data.get",
        params: "path: string",
        doc: "A data asset: {path, script, schema, fields (as in data.schemas, null when the schema is missing), stored: {field: value} (what the file sets), values: {field: value} (what data.load returns: defaults filled in), problems: [string]}.",
    },
    MethodDoc {
        name: "data.set",
        params: "path: string, values: {field: value|null}",
        doc: "Set fields of a data asset, each converted to its field's type (a vec3 or color is [x, y, z], an enum its variant name, a struct a map of its fields); null, or the declared default, resets a field. Nothing is written if one value does not fit. One undo step; a running game gets on_data_changed. Returns {stored}.",
    },
];

fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|v| !v.is_null())
}

fn from_editor(e: EditorError) -> RpcError {
    match e {
        EditorError::Invalid(m) => RpcError::invalid_params(m),
        other => RpcError::app(other.to_string()),
    }
}

fn req_str<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

/// Handles a `data.*` method; `None` for other methods.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "data.schemas" => {
            let list: Vec<Value> = core
                .data_schemas()
                .into_iter()
                .map(|(script, s)| {
                    json!({"script": script, "name": s.name(), "fields": fields_json(&s)})
                })
                .collect();
            Ok(json!({"schemas": list}))
        }
        "data.create" => (|| {
            let path = core
                .create_data_asset(
                    req_str(p, "path")?,
                    req_str(p, "script")?,
                    req_str(p, "schema")?,
                )
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        })(),
        "data.get" => (|| {
            core.data_asset_json(req_str(p, "path")?)
                .map_err(from_editor)
        })(),
        "data.set" => (|| {
            let path = req_str(p, "path")?;
            let values = param(p, "values")
                .and_then(Value::as_object)
                .ok_or_else(|| RpcError::invalid_params("missing object parameter `values`"))?;
            if values.len() > MAX_FIELDS {
                return Err(RpcError::invalid_params("too many fields"));
            }
            let mut fields = BTreeMap::new();
            for (k, v) in values {
                let value = if v.is_null() {
                    None
                } else {
                    Some(
                        DataValue::from_json(v)
                            .map_err(|e| RpcError::invalid_params(format!("`{k}`: {e}")))?,
                    )
                };
                fields.insert(k.clone(), value);
            }
            let stored = core
                .set_data_fields(path, &fields, false)
                .map_err(from_editor)?;
            let stored: serde_json::Map<String, Value> =
                stored.into_iter().map(|(k, v)| (k, v.to_json())).collect();
            Ok(json!({"stored": stored}))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::methods::{Effects, dispatch};
    use super::super::server::RpcError;
    use crate::core::EditorCore;

    fn try_call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        dispatch(core, None, method, &params, &mut Effects::default())
    }

    fn call(core: &mut EditorCore, method: &str, params: Value) -> Value {
        try_call(core, method, params.clone())
            .unwrap_or_else(|e| panic!("{method}({params}) failed: {e:?}"))
    }

    const ITEMS: &str = "enum Rarity { Common, Rare }\nstruct Stats { hp: int = 10 }\nstruct Item {\n    name: str = \"Item\"\n    damage: int = 1\n    tint: color = vec3(1, 1, 1)\n    rarity: Rarity = Rarity.Common\n    drop: prefab\n    stats: Stats\n    tags: [str]\n}\nstruct Spawner { target: entity }\n";

    /// An agent defines a struct, makes an item from it, tunes it, plays
    /// a script that loads it and undoes an edit.
    #[test]
    fn agent_makes_and_tunes_a_data_asset() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        call(
            &mut core,
            "script.write",
            json!({"path": "scripts/items.spk", "source": ITEMS}),
        );
        let schemas = call(&mut core, "data.schemas", json!({}));
        let names: Vec<&str> = schemas["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["script"] == "scripts/items.spk")
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Item", "Stats"], "no Spawner: it holds an entity");
        let item = schemas["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "Item")
            .unwrap();
        let fields = item["fields"].as_array().unwrap();
        assert_eq!(fields[2]["asset"], "color");
        assert_eq!(fields[2]["default"], json!([1.0, 1.0, 1.0]));
        assert_eq!(fields[3]["variants"][1]["name"], "Rare");
        assert_eq!(fields[4]["asset"], "prefab");
        assert_eq!(fields[5]["fields"][0]["name"], "hp");
        assert_eq!(fields[6]["element"]["type"], "str");

        let r = call(
            &mut core,
            "data.create",
            json!({"path": "items/sword.data.ron", "script": "scripts/items.spk", "schema": "Item"}),
        );
        assert_eq!(r["path"], "items/sword.data.ron");
        assert!(
            try_call(
                &mut core,
                "data.create",
                json!({"path": "items/sword.data.ron", "script": "scripts/items.spk", "schema": "Item"})
            )
            .is_err(),
            "an existing file is kept"
        );
        let e = try_call(
            &mut core,
            "data.create",
            json!({"path": "items/x.data.ron", "script": "scripts/items.spk", "schema": "Itme"}),
        )
        .unwrap_err();
        assert!(
            e.message
                .contains("declares no struct `Itme` (it has Item, Spawner, Stats)"),
            "{}",
            e.message
        );
        assert!(
            try_call(
                &mut core,
                "data.create",
                json!({"path": "items/s.data.ron", "script": "scripts/items.spk", "schema": "Spawner"})
            )
            .is_err()
        );

        let r = call(
            &mut core,
            "data.set",
            json!({"path": "items/sword.data.ron", "values": {
                "name": "Sword", "damage": 12, "tint": [1, 0.5, 0], "rarity": "Rare",
                "stats": {"hp": 30}, "tags": ["sharp"], "drop": "prefabs/coin.prefab.ron",
            }}),
        );
        assert_eq!(r["stored"]["tint"], json!([1.0, 0.5, 0.0]), "{r}");
        assert_eq!(r["stored"]["stats"], json!({"hp": 30}));
        // A default is not stored; null resets.
        let r = call(
            &mut core,
            "data.set",
            json!({"path": "items/sword.data.ron", "values": {"damage": 1, "tags": null}}),
        );
        assert!(
            r["stored"].get("damage").is_none() && r["stored"].get("tags").is_none(),
            "{r}"
        );
        // Values must fit their fields; nothing is written otherwise.
        for (values, says) in [
            (json!({"damage": "lots"}), "`damage` is a `int`"),
            (json!({"tint": [1, 2]}), "`tint` is a `color`"),
            (json!({"rarity": "Epic"}), "`rarity`"),
            (json!({"name": "ok", "nope": 1}), "has no field `nope`"),
        ] {
            let e = try_call(
                &mut core,
                "data.set",
                json!({"path": "items/sword.data.ron", "values": values}),
            )
            .unwrap_err();
            assert!(e.message.contains(says), "{}", e.message);
        }
        let got = call(
            &mut core,
            "data.get",
            json!({"path": "items/sword.data.ron"}),
        );
        assert_eq!(got["schema"], "Item");
        assert_eq!(got["values"]["name"], "Sword");
        assert_eq!(got["values"]["damage"], 1);
        assert_eq!(got["values"]["rarity"], "Rare");
        assert_eq!(got["values"]["stats"]["hp"], 30);
        assert_eq!(got["problems"], json!([]));

        // Undo restores the file as it was before the last edit.
        call(&mut core, "history.undo", json!({}));
        let got = call(
            &mut core,
            "data.get",
            json!({"path": "items/sword.data.ron"}),
        );
        assert_eq!(got["values"]["damage"], 12);

        // The game loads what the editor wrote.
        call(
            &mut core,
            "script.write",
            json!({"path": "scripts/user.spk", "source": "import \"scripts/items.spk\" as items\nexport var seen: str = \"\"\nfn look() {\n    let it = data.load<items.Item>(\"items/sword.data.ron\")\n    seen = f\"{it.name} {it.damage} {it.stats.hp} {it.rarity}\"\n}\nfn on_start() { look() }\nfn on_data_changed(path: str) { look() }\n"}),
        );
        let id = call(
            &mut core,
            "entity.create",
            json!({"name": "User", "components": {"script": {"path": "scripts/user.spk"}}}),
        )["id"]
            .as_u64()
            .unwrap();
        call(&mut core, "play.start", json!({}));
        call(&mut core, "play.step", json!({}));
        let vars = call(&mut core, "script.variables", json!({"id": id}));
        assert!(
            vars.to_string().contains("Sword 12 30 Rarity.Rare"),
            "{vars}"
        );
        // Tuned while it runs: the game sees it at once.
        call(
            &mut core,
            "data.set",
            json!({"path": "items/sword.data.ron", "values": {"damage": 99}}),
        );
        let vars = call(&mut core, "script.variables", json!({"id": id}));
        assert!(
            vars.to_string().contains("Sword 99 30 Rarity.Rare"),
            "{vars}"
        );
        call(&mut core, "play.stop", json!({}));

        // A struct that lost a field: the file still reads, with problems.
        call(
            &mut core,
            "script.write",
            json!({"path": "scripts/items.spk", "source": ITEMS.replace("    tags: [str]\n", "")}),
        );
        let got = call(
            &mut core,
            "data.get",
            json!({"path": "items/sword.data.ron"}),
        );
        assert_eq!(got["values"]["name"], "Sword");
        assert!(
            got["problems"]
                .to_string()
                .contains("`tags` is not a field of `Item` (any more); it is ignored"),
            "{got}"
        );
        assert!(
            try_call(
                &mut core,
                "data.get",
                json!({"path": "items/none.data.ron"})
            )
            .is_err()
        );
        assert!(try_call(&mut core, "data.get", json!({"path": "../x.data.ron"})).is_err());
    }
}
