"""Evidence attached to each workbench metric for its stated interval."""


def metric(kind, basis, scope="运行起点至快照时点", *, reason=None, **counts):
    return {"kind": kind, "basis": basis, "scope": scope, "reason": reason, **counts}


def first_pass(passed, failed):
    inspected = passed + failed
    return round(100 * passed / inspected, 2) if inspected else None


def external_metrics(opening, observed, flow, faults, minutes):
    """Project only metrics supported by the current external receipt contract."""
    raw = observed["raw"]
    totals = {
        "orders": observed["orders"], "good": observed["finished"], "failed": None,
        "firstPass": None, "shortages": None, "stockOpening": opening, "stockReceived": 0,
        "stockConsumed": opening - raw, "stockClosing": raw,
        "medianPrestart": flow[0]["minutes"] if flow else None,
        "stopMinutes": sum((fault["end"] if fault["end"] is not None else minutes)
                           - fault["minute"] for fault in faults),
    }
    metrics = {
        "orders": metric("measured", "来源工单计数"),
        "good": metric("measured", "来源完工入库或批量读回"),
        "stockOpening": metric("measured", "来源初始化库存读回", "运行起点"),
        "stockClosing": metric("measured", "来源原料读回", "快照时点"),
        "stockReceived": metric("preset", "固定场景未安排补货"),
        "stockConsumed": metric("derived", "期初与期末原料差额，采用无补货场景约束"),
        "medianPrestart": metric("derived", "DES 工单到达与开工台账",
                                 reason=None if flow else "窗口内无已开工工单"),
        "stopMinutes": metric("derived", "DES 停复机分钟，已与来源停复机计数及开放状态对账"),
    }
    for name in ("failed", "firstPass"):
        metrics[name] = metric("unknown", "来源读回", reason="来源未读回首检通过数和首检总数")
    metrics["shortages"] = metric("unknown", "来源读回", "快照时点",
                                  reason="来源未读回工单缺料阻塞状态")
    return totals, metrics
