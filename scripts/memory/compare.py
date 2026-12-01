#!/usr/bin/env python3
"""Compare Chrome-format heap snapshots. Reports evidence, never a leak verdict."""
import argparse
import collections
import json


def load(filename):
    with open(filename, encoding="utf-8") as source:
        data = json.load(source)
    meta = data["snapshot"]["meta"]
    fields = meta["node_fields"]
    width = len(fields)
    raw = data["nodes"]
    if len(raw) != data["snapshot"]["node_count"] * width:
        raise ValueError("invalid node count")
    nodes = [dict(zip(fields, raw[i:i + width])) for i in range(0, len(raw), width)]
    edge_fields = meta["edge_fields"]
    edge_width = len(edge_fields)
    edges = data["edges"]
    if len(edges) != data["snapshot"]["edge_count"] * edge_width:
        raise ValueError("invalid edge count")
    strings = data["strings"]
    types = meta["edge_types"][edge_fields.index("type")]
    incoming = collections.defaultdict(list)
    cursor = 0
    groups = collections.defaultdict(lambda: [0, 0])
    for index, node in enumerate(nodes):
        node["display_name"] = strings[node["name"]]
        group = groups[node["display_name"]]
        group[0] += 1
        group[1] += node["self_size"]
        for _ in range(node["edge_count"]):
            edge = dict(zip(edge_fields, edges[cursor:cursor + edge_width]))
            cursor += edge_width
            target = edge["to_node"]
            if target % width or not 0 <= target // width < len(nodes):
                raise ValueError("invalid edge target")
            kind = types[edge["type"]]
            label = str(edge["name_or_index"]) if kind in ("element", "hidden") else strings[edge["name_or_index"]]
            if kind != "weak":
                incoming[target // width].append((index, label))
    if cursor != len(edges):
        raise ValueError("edge_count does not match node edges")
    return data, nodes, groups, incoming


def root_path(nodes, incoming, target):
    todo = collections.deque([target])
    previous = {target: None}
    while todo:
        current = todo.popleft()
        if current == 0:
            path = []
            while previous[current] is not None:
                child, label = previous[current]
                path.append(f"{nodes[current]['display_name']} --{label}-->")
                current = child
            path.append(nodes[target]["display_name"])
            return " ".join(path)
        for parent, label in incoming[current]:
            if parent not in previous:
                previous[parent] = (current, label)
                todo.append(parent)
    return "no strong root path represented in snapshot"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before")
    parser.add_argument("after")
    parser.add_argument("--limit", type=int, default=10)
    args = parser.parse_args()
    before, old_nodes, old_groups, _ = load(args.before)
    after, nodes, groups, incoming = load(args.after)
    print("Counts and shallow bytes; these are not retained sizes or RSS.")
    print("Snapshot coverage:", json.dumps(after.get("lexe", {}), ensure_ascii=False))
    changes = [(name, count - old_groups.get(name, [0, 0])[0], size - old_groups.get(name, [0, 0])[1]) for name, (count, size) in groups.items()]
    for name, count, size in sorted(changes, key=lambda change: change[2], reverse=True)[:args.limit]:
        print(f"{size:+12d} bytes {count:+8d} nodes  {name}")
    # IDs are comparable only within the same runtime/process. Require the caller
    # to collect snapshots from that runtime, and never infer equality from names.
    if before.get("lexe", {}).get("runtimeId") != after.get("lexe", {}).get("runtimeId") or not after.get("lexe", {}).get("runtimeId"):
        print("Object-level comparison unavailable: matching runtimeId is required.")
        return
    old_ids = {node["id"] for node in old_nodes}
    candidates = [(i, node) for i, node in enumerate(nodes) if node["id"] not in old_ids]
    print("Largest newly observed objects and represented root paths:")
    for index, node in sorted(candidates, key=lambda item: item[1]["self_size"], reverse=True)[:args.limit]:
        print(f"{node['self_size']:12d} bytes id={node['id']}: {root_path(nodes, incoming, index)}")


if __name__ == "__main__":
    main()
