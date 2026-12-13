use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

fn id(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        _ => Err("工作流节点 ID 无效。".into()),
    }
}
pub fn convert_frontend(graph: &Value, schemas: &Value) -> Result<Value, String> {
    let nodes = graph["nodes"]
        .as_array()
        .ok_or("前端工作流缺少 nodes 数组。")?;
    let links = graph["links"]
        .as_array()
        .ok_or("前端工作流缺少 links 数组。")?;
    let mut node_map = HashMap::new();
    let mut link_map = HashMap::new();
    for node in nodes {
        node_map.insert(id(&node["id"])?, node);
    }
    for link in links {
        let array = link
            .as_array()
            .ok_or("当前支持 links 数组条目格式；此工作流可能来自更新的前端，请导出 API 格式。")?;
        if array.len() < 6 {
            return Err("工作流连线格式无效。".into());
        }
        link_map.insert(id(&array[0])?, (id(&array[1])?, array[2].clone()));
    }
    let mut output = Map::new();
    for node in nodes {
        let node_id = id(&node["id"])?;
        let class = node["type"].as_str().ok_or("节点没有 type。")?;
        if matches!(class, "Reroute" | "PrimitiveNode" | "Note" | "MarkdownNote") {
            continue;
        }
        if node["mode"].as_i64().is_some_and(|m| m == 2) {
            continue;
        }
        if node["mode"].as_i64() == Some(4) {
            return Err(format!(
                "节点 {node_id} 是旁路模式，无法安全推断其输出；请在 ComfyUI 导出 API 格式。"
            ));
        }
        let schema = schemas
            .get(class)
            .ok_or_else(|| format!("后端缺少 {class} 节点定义。请安装节点或导出 API 格式。"))?;
        let mut connections = HashMap::new();
        if let Some(inputs) = node["inputs"].as_array() {
            for input in inputs {
                if let (Some(name), Some(link)) = (
                    input["name"].as_str(),
                    input.get("link").filter(|v| !v.is_null()),
                ) {
                    connections.insert(
                        name.to_owned(),
                        resolve_link(&id(link)?, &link_map, &node_map, &mut HashSet::new())?,
                    );
                }
            }
        }
        let mut values = Map::new();
        let widgets = node["widgets_values"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut index = 0usize;
        for group in ["required", "optional"] {
            if let Some(parameters) = schema["input"][group].as_object() {
                for (name, definition) in parameters {
                    if let Some(link) = connections.remove(name) {
                        values.insert(name.clone(), link);
                        continue;
                    }
                    if let Some(widget) =
                        node["widgets_values"].as_object().and_then(|v| v.get(name))
                    {
                        values.insert(name.clone(), widget.clone());
                        continue;
                    }
                    let kind = &definition[0];
                    let options = &definition[1];
                    let is_widget = kind.is_array()
                        || matches!(kind.as_str(), Some("INT" | "FLOAT" | "STRING" | "BOOLEAN"));
                    if is_widget && options["forceInput"].as_bool() != Some(true) {
                        let widget = widgets.get(index).ok_or_else(|| {
                            format!(
                                "节点 {node_id} ({class}) 缺少 {name} 的控件值。请导出 API 格式。"
                            )
                        })?;
                        if kind.is_array() && !kind.as_array().unwrap().contains(widget) {
                            return Err(format!(
                                "节点 {node_id} 的 {name} 值不在后端选项中，无法可靠转换。"
                            ));
                        }
                        if matches!(kind.as_str(), Some("INT" | "FLOAT")) && !widget.is_number() {
                            return Err(format!(
                                "节点 {node_id} 的 {name} 数值映射不匹配。请导出 API 格式。"
                            ));
                        }
                        values.insert(name.clone(), widget.clone());
                        index += 1;
                        if (options["control_after_generate"].as_bool() == Some(true)
                            || name == "seed"
                            || name == "noise_seed")
                            && widgets.get(index).and_then(Value::as_str).is_some_and(|s| {
                                matches!(s, "fixed" | "increment" | "decrement" | "randomize")
                            })
                        {
                            index += 1;
                        }
                    } else if group == "required" {
                        return Err(format!("节点 {node_id} 的必需输入 {name} 未连接。"));
                    }
                }
            }
        }
        if index != widgets.len() && !widgets.is_empty() {
            return Err(format!("节点 {node_id} ({class}) 含自定义控件，控件数量无法匹配后端定义。请从 ComfyUI 导出 API 格式。"));
        }
        if !connections.is_empty() {
            return Err(format!(
                "节点 {node_id} 包含后端定义之外的动态输入，请导出 API 格式。"
            ));
        }
        output.insert(node_id,json!({"class_type":class,"inputs":values,"_meta":{"title":node.get("title").and_then(Value::as_str).unwrap_or(class)}}));
    }
    if output.is_empty() {
        return Err("工作流没有可执行节点。".into());
    }
    for node in output.values() {
        for input in node["inputs"].as_object().unwrap().values() {
            if let Some(link) = input
                .as_array()
                .filter(|a| a.len() == 2 && a[0].is_string())
            {
                if !output.contains_key(link[0].as_str().unwrap()) {
                    return Err("工作流引用了被禁用或未转换的节点，请导出 API 格式。".into());
                }
            }
        }
    }
    Ok(Value::Object(output))
}
fn resolve_link(
    link: &str,
    links: &HashMap<String, (String, Value)>,
    nodes: &HashMap<String, &Value>,
    visited: &mut HashSet<String>,
) -> Result<Value, String> {
    if !visited.insert(link.to_owned()) {
        return Err("工作流重路由连线形成循环。".into());
    }
    let (source, slot) = links
        .get(link)
        .ok_or_else(|| format!("找不到连线 {link}"))?;
    let node = nodes
        .get(source)
        .ok_or_else(|| format!("找不到来源节点 {source}"))?;
    match node["type"].as_str() {
        Some("Reroute") => {
            let next = node["inputs"][0]
                .get("link")
                .ok_or("Reroute 没有输入连接。")?;
            resolve_link(&id(next)?, links, nodes, visited)
        }
        Some("PrimitiveNode") => {
            if node["widgets_values"][0].is_null() {
                Err("PrimitiveNode 没有值。".into())
            } else {
                Ok(node["widgets_values"][0].clone())
            }
        }
        _ => Ok(json!([source, slot])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converts_simple_graph_and_preserves_links() {
        let graph = json!({"nodes":[{"id":1,"type":"Text","widgets_values":["hello"]},{"id":2,"type":"Save","inputs":[{"name":"text","link":10}],"widgets_values":["output"]}],"links":[[10,1,0,2,0,"STRING"]]});
        let schemas = json!({"Text":{"input":{"required":{"text":["STRING",{}]}}},"Save":{"input":{"required":{"text":["STRING",{"forceInput":true}],"prefix":["STRING",{}]}}}});
        let api = convert_frontend(&graph, &schemas).unwrap();
        assert_eq!(api["1"]["inputs"]["text"], "hello");
        assert_eq!(api["2"]["inputs"]["text"], json!(["1", 0]));
    }
    #[test]
    fn fails_on_missing_schema_instead_of_guessing() {
        assert!(convert_frontend(
            &json!({"nodes":[{"id":1,"type":"Custom"}],"links":[]}),
            &json!({})
        )
        .unwrap_err()
        .contains("缺少"));
    }
}
