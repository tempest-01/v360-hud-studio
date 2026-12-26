//! Source-preserving edits for a selection of siblings. No filesystem access.
use super::{find_node, move_node_in_text, EditorHitIndex, NodeKind};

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
    let base: String = node.id.chars().take(48).collect();
    let mut i = 1;
    while !used.insert(format!("{base}-copy-{i}")) {
        i += 1;
    }
    edits.push((
        span.start.byte..span.end.byte,
        serde_json::to_string(&format!("{base}-copy-{i}")).map_err(|e| e.to_string())?,
    ));
    if let NodeKind::Group { children } = &node.kind {
        for child in children {
            copy_ids(index, child, used, edits)?;
        }
    }
    Ok(())
}

fn origin(index: &EditorHitIndex, mut path: &str) -> Result<(f64, f64), String> {
    let (mut x, mut y) = (0., 0.);
    while let Some((parent, _)) = path.rsplit_once(".children[") {
        let node = find_node(&index.report().config.nodes, parent).ok_or("父组不存在")?;
        x += node.x as f64;
        y += node.y as f64;
        path = parent;
    }
    Ok((x, y))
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
        if (protected(&index, path)
            || (matches!(operation, "delete" | "move") && has_locked_child(node)))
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
        "paste" if items.len() == 1 => {
            let (snapshot, paths): (String, Vec<String>) =
                serde_json::from_str(name).map_err(|_| "剪贴内容无效")?;
            if paths.is_empty() || paths.len() > 64 {
                return Err("最多粘贴 64 层".into());
            }
            let clip = EditorHitIndex::parse(&snapshot).map_err(|e| e.to_string())?;
            let mut ids = std::collections::BTreeSet::new();
            super::collect_graph_ids(&index.report().config.nodes, &mut ids);
            for nodes in index.report().config.fragments.values() {
                super::collect_graph_ids(nodes, &mut ids)
            }
            let mut pasted = String::new();
            for path in paths {
                if !path.starts_with("$.nodes[") {
                    return Err("不支持共享片段".into());
                }
                let n = find_node(&clip.report().config.nodes, &path).ok_or("剪贴内容不存在")?;
                let span = clip.span(&path).ok_or("剪贴范围无效")?;
                let start = span.start.byte;
                let mut copy = snapshot[start..span.end.byte].to_owned();
                let mut edits = Vec::new();
                copy_ids(&clip, n, &mut ids, &mut edits)?;
                edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
                for (r, value) in edits {
                    copy.replace_range(r.start - start..r.end - start, &value);
                }
                pasted.push(',');
                pasted.push_str(&copy);
            }
            out.insert_str(items[0].2.end, &pasted);
        }
        "rename" if items.len() == 1 => {
            let node = items[0].1;
            let span = index
                .span(&format!("{}.id", node.source_path))
                .ok_or("无法定位图层名称")?;
            let id = name.trim();
            if id.is_empty() || id.len() > 64 {
                return Err("名称长度应为 1–64 字节".into());
            }
            let mut ids = std::collections::BTreeSet::new();
            super::collect_graph_ids(&index.report().config.nodes, &mut ids);
            if id != node.id && ids.contains(id) {
                return Err("图层名称重复".into());
            }
            out.replace_range(
                span.start.byte..span.end.byte,
                &serde_json::to_string(id).unwrap(),
            );
        }
        "before" | "after" | "inside" if items.len() == 1 => {
            let node = items[0].1;
            let path = &node.source_path;
            if !name.starts_with("$.nodes[")
                || name == path
                || name.starts_with(&format!("{path}.children["))
                || protected(&index, name)
                || has_locked_child(node)
            {
                return Err("不能移动到自身、后代或锁定图层".into());
            }
            let target = find_node(&index.report().config.nodes, name).ok_or("目标层不存在")?;
            let (sx, sy) = origin(&index, path)?;
            let (mut tx, mut ty) = origin(&index, name)?;
            if operation == "inside" {
                if !matches!(target.kind, NodeKind::Group { .. }) {
                    return Err("只能移入分组".into());
                }
                tx += target.x as f64;
                ty += target.y as f64;
            }
            let positioned = if (sx, sy) == (tx, ty) {
                text.to_owned()
            } else {
                move_node_in_text(text, path, node.x as f64 + sx - tx, node.y as f64 + sy - ty)?
            };
            let tmp = EditorHitIndex::parse(&positioned).map_err(|e| e.to_string())?;
            let src = tmp.span(path).ok_or("源图层不存在")?;
            let dst = tmp.span(name).ok_or("目标层不存在")?;
            let body = &positioned[src.start.byte..src.end.byte];
            out = super::remove_graph_node(&positioned, path)?;
            let removed = positioned.len() - out.len();
            let offset = |i: usize| if i >= src.end.byte { i - removed } else { i };
            match operation {
                "inside" => {
                    let start = offset(dst.start.byte);
                    let obj = &out[start..offset(dst.end.byte)];
                    let pos =
                        super::object_member_value_start(obj, "children").ok_or("无子层列表")?;
                    let tail = &obj[pos + 1..];
                    let comma = if tail.trim_start().starts_with(']') {
                        ""
                    } else {
                        ","
                    };
                    out.insert_str(start + pos + 1, &format!("{body}{comma}"));
                }
                "before" => out.insert_str(offset(dst.start.byte), &format!("{body},")),
                _ => out.insert_str(offset(dst.end.byte), &format!(",{body}")),
            }
        }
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
    fn reparent_preserves_world_position_and_rejects_cycles() {
        let g = edit(SAMPLE, &paths(&[0, 1]), "group", "pair", 0, 0).unwrap();
        let g = edit(&g, &paths(&[0]), "move", "", 8, -4).unwrap();
        let moved = edit(&g, &paths(&[1]), "inside", "$.nodes[0]", 0, 0).unwrap();
        let child = "$.nodes[0].children[0]";
        let idx = EditorHitIndex::parse(&moved).unwrap();
        let n = find_node(&idx.report().config.nodes, child).unwrap();
        assert_eq!((n.x, n.y), (32., 45.));
        assert!(edit(&moved, &paths(&[0]), "inside", child, 0, 0).is_err());
        let back = edit(&moved, &[child.to_owned()], "after", "$.nodes[0]", 0, 0).unwrap();
        let idx = EditorHitIndex::parse(&back).unwrap();
        let n = find_node(&idx.report().config.nodes, "$.nodes[1]").unwrap();
        assert_eq!((n.x, n.y), (40., 41.));
        assert!(back.contains("/* 保留 */"));
        assert!(edit(&back, &paths(&[1]), "rename", "pair", 0, 0).is_err());
        assert!(edit(&back, &paths(&[1]), "rename", "new-name", 0, 0).is_ok());
    }
    #[test]
    fn paste_uses_snapshot_and_fresh_ids() {
        let clip = serde_json::to_string(&(SAMPLE, paths(&[0, 1]))).unwrap();
        let changed = edit(SAMPLE, &paths(&[0]), "move", "", 10, 1).unwrap();
        let pasted = edit(&changed, &paths(&[2]), "paste", &clip, 0, 0).unwrap();
        let idx = EditorHitIndex::parse(&pasted).unwrap();
        let nodes = &idx.report().config.nodes;
        assert_eq!(nodes.len(), 5);
        assert_eq!(nodes[3].x, 10.);
        assert_eq!(nodes[0].x, 20.);
        assert_ne!(nodes[0].id, nodes[3].id);
        assert_ne!(nodes[1].id, nodes[4].id);
    }
    #[test]
    fn rejects_ambiguous_or_reordering_selection() {
        for ns in [&[0, 0], &[2, 0], &[0, 4]] {
            assert!(edit(SAMPLE, &paths(ns), "group", "group-3", 0, 0).is_err());
        }
        assert!(edit(SAMPLE, &paths(&[0, 1]), "group", "a", 0, 0).is_err());
    }
}
