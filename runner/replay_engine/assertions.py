"""Regression assertion evaluator supporting all 6 replay_assertions types."""

from __future__ import annotations

import ast
import json
import operator
import re
import uuid
from typing import Any

from replay_engine.json_patch import JsonPatchError, get_by_pointer
from replay_engine.storage import now_ms

VALID_ASSERTION_TYPES = frozenset(
    {
        "json_schema",
        "regex_match",
        "max_cost_usd",
        "max_latency_ms",
        "tool_name_eq",
        "custom_expr",
    }
)


def _extract_response_body(resp_artifact: Any) -> Any:
    """Unwraps proxy response envelope (JSON body or SSE reconstructed text/tool_calls)."""
    if not isinstance(resp_artifact, dict):
        return resp_artifact
    if resp_artifact.get("stream"):
        text = resp_artifact.get("reconstructed_text", "")
        # Try parsing JSON if LLM returned JSON in SSE text
        if isinstance(text, str) and text.strip().startswith(("{", "[")):
            try:
                return json.loads(text)
            except Exception:
                pass
        return {
            "text": text,
            "tool_calls": resp_artifact.get("reconstructed_tool_calls", []),
            "status_code": resp_artifact.get("status_code"),
            "partial": resp_artifact.get("partial", False),
        }
    return resp_artifact.get("body", resp_artifact)


def _validate_json_schema(instance: Any, schema: dict[str, Any], path: str = "$") -> list[str]:
    """Dependency-free JSON Schema validator (Draft 7 subset)."""
    errors: list[str] = []
    expected_type = schema.get("type")
    if expected_type is not None:
        type_map = {
            "object": dict,
            "array": list,
            "string": str,
            "integer": int,
            "number": (int, float),
            "boolean": bool,
            "null": type(None),
        }
        types = expected_type if isinstance(expected_type, list) else [expected_type]
        matched = False
        for t in types:
            py_t = type_map.get(t)
            if py_t is None:
                continue
            if t in ("integer", "number") and isinstance(instance, bool):
                continue
            if isinstance(instance, py_t):
                matched = True
                break
        if not matched:
            errors.append(f"{path}: expected type {expected_type}, got {type(instance).__name__}")
            return errors

    if "enum" in schema and instance not in schema["enum"]:
        errors.append(f"{path}: value {instance!r} not in enum {schema['enum']!r}")

    if isinstance(instance, str):
        if "minLength" in schema and len(instance) < schema["minLength"]:
            errors.append(f"{path}: string length {len(instance)} < minLength {schema['minLength']}")
        if "maxLength" in schema and len(instance) > schema["maxLength"]:
            errors.append(f"{path}: string length {len(instance)} > maxLength {schema['maxLength']}")
        if "pattern" in schema and not re.search(schema["pattern"], instance):
            errors.append(f"{path}: string does not match pattern {schema['pattern']!r}")

    if isinstance(instance, (int, float)) and not isinstance(instance, bool):
        if "minimum" in schema and instance < schema["minimum"]:
            errors.append(f"{path}: {instance} < minimum {schema['minimum']}")
        if "maximum" in schema and instance > schema["maximum"]:
            errors.append(f"{path}: {instance} > maximum {schema['maximum']}")

    if isinstance(instance, dict):
        for req_key in schema.get("required", []):
            if req_key not in instance:
                errors.append(f"{path}: missing required property '{req_key}'")
        props = schema.get("properties", {})
        for k, subschema in props.items():
            if k in instance and isinstance(subschema, dict):
                errors.extend(_validate_json_schema(instance[k], subschema, f"{path}.{k}"))

    if isinstance(instance, list):
        if "minItems" in schema and len(instance) < schema["minItems"]:
            errors.append(f"{path}: array length {len(instance)} < minItems {schema['minItems']}")
        item_schema = schema.get("items")
        if isinstance(item_schema, dict):
            for idx, item in enumerate(instance):
                errors.extend(_validate_json_schema(item, item_schema, f"{path}[{idx}]"))

    return errors


# Safe AST-based expression evaluator for `custom_expr` (zero unsafe eval!)
_BIN_OPS = {
    ast.Add: operator.add,
    ast.Sub: operator.sub,
    ast.Mult: operator.mul,
    ast.Div: operator.truediv,
    ast.Mod: operator.mod,
}
_CMP_OPS = {
    ast.Eq: operator.eq,
    ast.NotEq: operator.ne,
    ast.Lt: operator.lt,
    ast.LtE: operator.le,
    ast.Gt: operator.gt,
    ast.GtE: operator.ge,
    ast.In: lambda a, b: a in b,
    ast.NotIn: lambda a, b: a not in b,
}


def _safe_eval_node(node: ast.AST, env: dict[str, Any]) -> Any:
    if isinstance(node, ast.Expression):
        return _safe_eval_node(node.body, env)
    if isinstance(node, ast.Constant):
        return node.value
    if isinstance(node, ast.Name):
        if node.id in env:
            return env[node.id]
        if node.id == "len":
            return len
        raise ValueError(f"Unknown identifier '{node.id}'")
    if isinstance(node, ast.UnaryOp):
        val = _safe_eval_node(node.operand, env)
        if isinstance(node.op, ast.Not):
            return not val
        if isinstance(node.op, ast.USub):
            return -val
        raise ValueError(f"Unsupported unary op {type(node.op).__name__}")
    if isinstance(node, ast.BoolOp):
        if isinstance(node.op, ast.And):
            return all(_safe_eval_node(v, env) for v in node.values)
        if isinstance(node.op, ast.Or):
            return any(_safe_eval_node(v, env) for v in node.values)
    if isinstance(node, ast.BinOp):
        fn = _BIN_OPS.get(type(node.op))
        if not fn:
            raise ValueError(f"Unsupported binary op {type(node.op).__name__}")
        return fn(_safe_eval_node(node.left, env), _safe_eval_node(node.right, env))
    if isinstance(node, ast.Compare):
        left = _safe_eval_node(node.left, env)
        for op, comparator in zip(node.ops, node.comparators):
            fn = _CMP_OPS.get(type(op))
            if not fn:
                raise ValueError(f"Unsupported comparison {type(op).__name__}")
            right = _safe_eval_node(comparator, env)
            if not fn(left, right):
                return False
            left = right
        return True
    if isinstance(node, ast.Subscript):
        target = _safe_eval_node(node.value, env)
        key = _safe_eval_node(node.slice, env)
        return target[key]
    if isinstance(node, ast.Attribute):
        target = _safe_eval_node(node.value, env)
        if isinstance(target, dict) and node.attr in target:
            return target[node.attr]
        raise ValueError(f"Attribute '{node.attr}' not accessible")
    if isinstance(node, ast.Call):
        func = _safe_eval_node(node.func, env)
        if func is not len:
            raise ValueError("Only len() function calls are permitted in custom_expr")
        args = [_safe_eval_node(a, env) for a in node.args]
        return func(*args)
    if isinstance(node, (ast.List, ast.Tuple)):
        return [_safe_eval_node(elt, env) for elt in node.elts]
    raise ValueError(f"Disallowed expression construct: {type(node).__name__}")


def safe_eval_expr(expr: str, env: dict[str, Any]) -> bool:
    tree = ast.parse(expr, mode="eval")
    return bool(_safe_eval_node(tree, env))


def evaluate_assertion(
    *,
    run_id: str,
    run_record: dict[str, Any],
    steps: list[dict[str, Any]],
    step_artifacts: dict[int, tuple[Any, Any]],
    assertion_input: dict[str, Any],
) -> dict[str, Any]:
    """Evaluates one assertion and returns a row dict ready for `replay_assertions`."""
    assertion_type = assertion_input["assertion_type"]
    if assertion_type not in VALID_ASSERTION_TYPES:
        raise ValueError(f"Unsupported assertion_type: {assertion_type!r}")

    step_index = assertion_input.get("step_index")
    spec = assertion_input.get("spec", {})

    step_by_idx = {s["step_index"]: s for s in steps}
    target_step = step_by_idx.get(step_index) if step_index is not None else None
    req_art, resp_art = step_artifacts.get(step_index, (None, None)) if step_index is not None else (None, None)

    passed = False
    summary = ""

    if assertion_type == "max_cost_usd":
        max_cost = float(spec.get("max_cost_usd", spec.get("value", 0.0)))
        actual_cost = (
            float(target_step["cost_usd"])
            if target_step is not None
            else float(run_record.get("total_cost_usd", 0.0))
        )
        passed = actual_cost <= max_cost
        scope = f"step {step_index}" if target_step is not None else "run total"
        summary = f"{scope} cost ${actual_cost:.6f} <= ${max_cost:.6f}"

    elif assertion_type == "max_latency_ms":
        max_ms = int(spec.get("max_latency_ms", spec.get("value", 0)))
        if target_step is not None:
            actual_ms = int(target_step.get("duration_ms") or 0)
            scope = f"step {step_index}"
        else:
            actual_ms = sum(int(s.get("duration_ms") or 0) for s in steps)
            scope = "run total"
        passed = actual_ms <= max_ms
        summary = f"{scope} latency {actual_ms}ms <= {max_ms}ms"

    elif assertion_type == "tool_name_eq":
        expected_tool = str(spec.get("tool_name", spec.get("expected", "")))
        if target_step is None:
            passed = False
            summary = f"step {step_index} not found"
        else:
            # Check step name and any LLM reconstructed tool calls
            detected_tools: list[str] = [target_step["name"]]
            if isinstance(resp_art, dict):
                for tc in resp_art.get("reconstructed_tool_calls", []):
                    fn_name = (tc.get("function") or {}).get("name")
                    if fn_name:
                        detected_tools.append(fn_name)
                body = resp_art.get("body")
                if isinstance(body, dict):
                    for ch in body.get("choices", []):
                        for tc in (ch.get("message") or {}).get("tool_calls", []):
                            fn_name = (tc.get("function") or {}).get("name")
                            if fn_name:
                                detected_tools.append(fn_name)
            passed = expected_tool in detected_tools
            summary = f"expected tool '{expected_tool}', observed {detected_tools}"

    elif assertion_type == "regex_match":
        pattern = str(spec.get("pattern", ""))
        pointer = spec.get("json_pointer")
        if target_step is None:
            passed = False
            summary = f"step {step_index} not found"
        else:
            body = _extract_response_body(resp_art)
            target_val = body
            if pointer:
                try:
                    target_val = get_by_pointer(body, pointer)
                except JsonPatchError as e:
                    target_val = None
                    summary = f"pointer lookup failed: {e}"
            if target_val is not None:
                haystack = target_val if isinstance(target_val, str) else json.dumps(target_val)
                m = re.search(pattern, haystack, flags=re.IGNORECASE | re.DOTALL)
                passed = m is not None
                preview = haystack[:120].replace("\n", " ")
                summary = f"regex /{pattern}/ {'matched' if passed else 'did not match'} in '{preview}'"

    elif assertion_type == "json_schema":
        schema = spec.get("schema", spec)
        pointer = spec.get("json_pointer")
        if target_step is None:
            passed = False
            summary = f"step {step_index} not found"
        else:
            instance = _extract_response_body(resp_art)
            if pointer:
                try:
                    instance = get_by_pointer(instance, pointer)
                except JsonPatchError as e:
                    passed = False
                    summary = f"pointer lookup failed: {e}"
                    instance = None
            if instance is not None:
                errs = _validate_json_schema(instance, schema)
                passed = len(errs) == 0
                summary = "schema valid" if passed else "; ".join(errs[:3])

    elif assertion_type == "custom_expr":
        expr = str(spec.get("expr", spec.get("expression", "False")))
        resp_body = _extract_response_body(resp_art)
        req_body = req_art.get("body") if isinstance(req_art, dict) else req_art
        env = {
            "run": run_record,
            "steps": steps,
            "step": target_step or {},
            "request": req_body,
            "response": resp_body,
            "status_code": target_step.get("status_code") if target_step else None,
            "cost_usd": target_step.get("cost_usd") if target_step else run_record.get("total_cost_usd", 0.0),
            "duration_ms": target_step.get("duration_ms") if target_step else sum(int(s.get("duration_ms") or 0) for s in steps),
            "input_tokens": target_step.get("input_tokens") if target_step else run_record.get("total_input_tokens", 0),
            "output_tokens": target_step.get("output_tokens") if target_step else run_record.get("total_output_tokens", 0),
        }
        try:
            passed = safe_eval_expr(expr, env)
            summary = f"expr `{expr}` evaluated to {passed}"
        except Exception as exc:
            passed = False
            summary = f"expr error: {exc}"

    return {
        "assertion_id": f"asrt_{uuid.uuid4().hex[:16]}",
        "run_id": run_id,
        "step_index": step_index,
        "assertion_type": assertion_type,
        "spec_json": json.dumps(spec),
        "passed": 1 if passed else 0,
        "actual_summary": summary,
        "evaluated_at_ms": now_ms(),
    }
