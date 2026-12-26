//! Source-preserving edits for a selection of siblings. No filesystem access.
use super::{EditorHitIndex, NodeKind, find_node, move_node_in_text};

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
    fn rejects_ambiguous_or_reordering_selection() {
        for ns in [&[0, 0], &[2, 0], &[0, 4]] {
            assert!(edit(SAMPLE, &paths(ns), "group", "group-3", 0, 0).is_err());
        }
        assert!(edit(SAMPLE, &paths(&[0, 1]), "group", "a", 0, 0).is_err());
    }
}
