//! Source-preserving edits for a selection of siblings. No filesystem access.
use super::{EditorHitIndex, NodeKind, find_node, move_node_in_text};

pub(super) fn protected(index: &EditorHitIndex, path: &str) -> bool {
    let nodes = &index.report().config.nodes;
    let mut current = path;
    loop {
        if find_node(nodes, current).is_some_and(|n| n.locked) {
            return true;
        }
        match current.rsplit_once(".children[") {
            Some((parent, _)) => current = parent,
            None => return false,
        }
    }
}

pub(super) fn has_locked_child(node: &super::Node) -> bool {
    match &node.kind {
        NodeKind::Group { children } => children
            .iter()
            .any(|child| child.locked || has_locked_child(child)),
        _ => false,
    }
}

fn copy_ids(
    index: &EditorHitIndex,
    node: &super::Node,
    used: &mut std::collections::BTreeSet<String>,
    edits: &mut Vec<(std::ops::Range<usize>, String)>,
) -> Result<(), String> {
    let span = index
        .span(&format!("{}.id", node.source_path))
        .ok_or("无法定位图层 ID")?;
    let base = &node.id[..node.id.len().min(48)];
    let mut i = 1;
    while !used.insert(format!("{base}-copy-{i}")) {
        i += 1;
    }
    edits.push((
        span.start.byte..span.end.byte,
        format!(r#""{base}-copy-{i}""#),
    ));
    if let NodeKind::Group { children } = &node.kind {
        for child in children {
            copy_ids(index, child, used, edits)?;
        }
    }
    Ok(())
}

pub(super) fn edit(
    text: &str,
    paths: &[String],
    operation: &str,
    name: &str,
    dx: i32,
    dy: i32,
) -> Result<String, String> {
    if paths.is_empty() || paths.len() > 64 {
        return Err("请选择 1–64 个图层".into());
    }
    let index = EditorHitIndex::parse(text).map_err(|e| e.to_string())?;
    if let Some(d) = index.report().diagnostics.first() {
        return Err(d.to_string());
    }
    let mut parent = None;
    let mut items = Vec::new();
    for path in paths {
        let (base, suffix) = path.rsplit_once('[').ok_or("图层路径无效")?;
        if !base.starts_with("$.nodes") || parent.is_some_and(|p| p != base) {
            return Err("请只选择同一父级的非共享图层".into());
        }
        parent = Some(base);
        let position = suffix
            .strip_suffix(']')
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or("图层下标无效")?;
        let node = find_node(&index.report().config.nodes, path).ok_or("所选图层已变化")?;
        if (protected(&index, path) || (matches!(operation, "delete" | "move") && has_locked_child(node)))
            && !matches!(operation, "unlock" | "show" | "hide" | "lock" | "copy")
        {
            return Err("选区包含锁定图层，请先解锁".into());
        }
        let span = index.span(path).ok_or("无法定位图层源码")?;
        items.push((position, node, span.start.byte..span.end.byte));
    }
    items.sort_by_key(|e| e.0);
    if items
        .windows(2)
        .any(|w| w[0].0 == w[1].0 || w[0].2.end > w[1].2.start)
    {
        return Err("图层重复或范围重叠".into());
    }
    let mut out = text.to_owned();
    match operation {
        "hide" | "show" | "lock" | "unlock" => {
            let key = if matches!(operation, "hide" | "show") {
                "hidden"
            } else {
                "locked"
            };
            let flag = serde_json::Value::Bool(true);
            for (_, node, _) in items {
                let v = matches!(operation, "hide" | "lock").then_some(&flag);
                out = super::update_graph_property(&out, &node.source_path, key, v)?;
            }
        }
        "copy" => {
            let mut ids = std::collections::BTreeSet::new();
            super::collect_graph_ids(&index.report().config.nodes, &mut ids);
            for nodes in index.report().config.fragments.values() {
                super::collect_graph_ids(nodes, &mut ids)
            }
            for (_, node, range) in items.into_iter().rev() {
                let mut copy = text[range.clone()].to_owned();
                let mut edits = Vec::new();
                copy_ids(&index, node, &mut ids, &mut edits)?;
                edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
                for (r, value) in edits {
                    copy.replace_range(r.start - range.start..r.end - range.start, &value);
                }
                out.insert_str(range.end, &format!(",\n{copy}"));
            }
        }
        "delete" => {
            // Highest index first keeps the remaining paths stable.
            for (_, node, _) in items.into_iter().rev() {
                out = super::remove_graph_node(&out, &node.source_path)?;
            }
        }
        "move" => {
            if dx.unsigned_abs() > 480 || dy.unsigned_abs() > 480 {
                return Err("移动距离超出画布".into());
            }
            for (_, node, _) in items {
                out = move_node_in_text(
                    &out,
                    &node.source_path,
                    node.x as f64 + dx as f64,
                    node.y as f64 + dy as f64,
                )?;
            }
        }
        "group" => {
            if items.len() < 2 || items.windows(2).any(|w| w[0].0 + 1 != w[1].0) {
                return Err("请选择同级连续图层，以保持绘制顺序".into());
            }
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 64 {
                return Err("组名应为 1–64 个字符".into());
            }
            let mut ids = std::collections::BTreeSet::new();
            super::collect_graph_ids(&index.report().config.nodes, &mut ids);
            if ids.contains(name) {
                return Err("组名已存在".into());
            }
            let encoded = serde_json::to_string(name).map_err(|e| e.to_string())?;
            let start = items[0].2.start;
            let end = items.last().unwrap().2.end;
            out.insert_str(end, "]}");
            out.insert_str(
                start,
                &format!(r#"{{"id":{encoded},"type":"group","x":0,"y":0,"children":["#),
            );
        }
        "ungroup" => {
            let [(_, node, range)] = items.as_slice() else {
                return Err("请选择一个组".into());
            };
            let NodeKind::Group { children } = &node.kind else {
                return Err("请选择一个普通组".into());
            };
            if children.is_empty() {
                return Err("空组不能解组".into());
            }
            let body = &text[range.clone()];
            let start = super::object_member_value_start(body, "children").ok_or("缺少子图层")?;
            let end = super::value_end(body.as_bytes(), start).ok_or("子图层范围无效")?;
            let wrapper = format!("{}[]{}", &body[..start], &body[end..]);
            let empty: serde_json::Value = serde_json::from_str(&wrapper)
                .map_err(|_| "组外壳含注释，请在 JSONC 中手动解组以保留注释")?;
            if empty.as_object().is_none_or(|obj| {
                obj.keys()
                    .any(|k| !matches!(k.as_str(), "id" | "type" | "x" | "y" | "children"))
            }) {
                return Err("组包含额外属性，请在 JSONC 中解组".into());
            }
            if node.x != 0.0 || node.y != 0.0 {
                for child in children {
                    out = move_node_in_text(
                        &out,
                        &child.source_path,
                        child.x as f64 + node.x as f64,
                        child.y as f64 + node.y as f64,
                    )?;
                }
            }
            let updated = EditorHitIndex::parse(&out).map_err(|e| e.to_string())?;
            let span = updated.span(&node.source_path).ok_or("组范围无效")?;
            let range = span.start.byte..span.end.byte;
            let body = &out[range.clone()];
            let start = super::object_member_value_start(body, "children").ok_or("缺少子图层")?;
            let end = super::value_end(body.as_bytes(), start).ok_or("子图层范围无效")?;
            let inner = body[start..end]
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .ok_or("子图层必须为数组")?
                .to_owned();
            out.replace_range(range, &inner);
        }
        _ => return Err("不支持的图层操作".into()),
    }
    let checked = EditorHitIndex::parse(&out).map_err(|e| e.to_string())?;
    if let Some(d) = checked.report().diagnostics.first() {
        return Err(d.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = r##"{"version":1,"nodes":[{"type":"rect","id":"a","x":10,"y":11,"width":12,"height":13,"color":"#ffffff"},/* 保留 */{"type":"text","id":"b","x":30,"y":31,"text":"测试","size":18,"color":"#aaaaaa"},{"type":"text","id":"c","x":40,"y":41,"text":"c","size":18,"color":"#ffffff"}]}"##;
    fn paths(ns: &[usize]) -> Vec<String> {
        ns.iter().map(|n| format!("$.nodes[{n}]")).collect()
    }
    #[test]
    fn flags_and_copy_preserve_other_source() {
        let hidden = edit(SAMPLE, &paths(&[0, 1]), "hide", "", 0, 0).unwrap();
        assert_eq!(hidden.matches("hidden").count(), 2);
        let shown = edit(&hidden, &paths(&[0, 1]), "show", "", 0, 0).unwrap();
        let locked = edit(&shown, &paths(&[1]), "lock", "", 0, 0).unwrap();
        assert!(edit(&locked, &paths(&[0, 1]), "delete", "", 0, 0).is_err());
        let unlocked = edit(&locked, &paths(&[1]), "unlock", "", 0, 0).unwrap();
        let grouped = edit(&unlocked, &paths(&[0, 1]), "group", "pair", 0, 0).unwrap();
        let copy = edit(&grouped, &paths(&[0]), "copy", "", 0, 0).unwrap();
        assert!(copy.contains("a-copy-1") && copy.contains("pair-copy-1"));
        assert_eq!(copy.matches("/* 保留 */").count(), 2);
        let deleted = edit(&copy, &paths(&[0, 1]), "delete", "", 0, 0).unwrap();
        assert_eq!(
            EditorHitIndex::parse(&deleted)
                .unwrap()
                .report()
                .config
                .nodes
                .len(),
            1
        );
    }
    #[test]
    fn gallery_insertion_and_graph_update_keep_parameters() {
        for style in ["ticks", "arc", "double", "dots", "needle", "bars"] {
            let out = super::super::add_graph_node(SAMPLE, &format!("gauge-{style}")).unwrap();
            let out = super::super::update_graph_property(
                &out,
                "$.nodes[3]",
                "ticks",
                Some(&serde_json::json!(55)),
            )
            .unwrap();
            let model = super::super::editor_graph_model(out).unwrap();
            assert_eq!(model.nodes[3].fields["gauge"], style);
            assert_eq!(model.nodes[3].fields["ticks"], 55);
        }
    }
    #[test]
    fn nested_round_trip_preserves_bytes() {
        let grouped = edit(SAMPLE, &paths(&[1, 0]), "group", "group-1", 0, 0).unwrap();
        let outer = edit(&grouped, &paths(&[0, 1]), "group", "group-2", 0, 0).unwrap();
        let inner = edit(&outer, &paths(&[0]), "ungroup", "", 0, 0).unwrap();
        assert_eq!(
            edit(&inner, &paths(&[0]), "ungroup", "", 0, 0).unwrap(),
            SAMPLE
        );
    }
    #[test]
    fn parent_offset_survives_ungroup() {
        let grouped = edit(SAMPLE, &paths(&[0, 1]), "group", "group-1", 0, 0).unwrap();
        let moved = edit(&grouped, &paths(&[0]), "move", "", 4, -2).unwrap();
        let out = edit(&moved, &paths(&[0]), "ungroup", "", 0, 0).unwrap();
        assert_eq!(
            out,
            edit(SAMPLE, &paths(&[0, 1]), "move", "", 4, -2).unwrap()
        );
        assert!(out.contains("/* 保留 */"));
    }
    #[test]
    fn group_delete_respects_descendant_lock() {
        let group = edit(SAMPLE, &paths(&[0, 1]), "group", "pair", 0, 0).unwrap();
        let frozen = edit(
            &group,
            &["$.nodes[0].children[0]".to_owned()],
            "lock",
            "",
            0,
            0,
        )
        .unwrap();
        assert!(edit(&frozen, &paths(&[0]), "move", "", 1, 1).is_err());
        assert!(edit(&frozen, &paths(&[0]), "delete", "", 0, 0).is_err());
        assert!(super::super::remove_graph_node(&frozen, "$.nodes[0]").is_err());
    }
    #[test]
    fn rejects_ambiguous_or_reordering_selection() {
        for ns in [&[0, 0], &[2, 0], &[0, 4]] {
            assert!(edit(SAMPLE, &paths(ns), "group", "group-3", 0, 0).is_err());
        }
        assert!(edit(SAMPLE, &paths(&[0, 1]), "group", "a", 0, 0).is_err());
    }
}
