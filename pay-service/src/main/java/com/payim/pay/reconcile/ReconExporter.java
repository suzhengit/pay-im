package com.payim.pay.reconcile;

import com.fasterxml.jackson.databind.ObjectMapper;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** 差错报表导出:CSV(UTF-8,首行表头)与 JSON。 */
public final class ReconExporter {
  private static final ObjectMapper MAPPER = new ObjectMapper();

  private ReconExporter() {}

  public static String toCsv(ReconReport r) {
    StringBuilder sb = new StringBuilder();
    sb.append(
        "batch_id,biz_date,diff_type,ref_type,ref_id,expected,actual,diff_amount,status,detail\n");
    for (ReconDiff d : r.diffs()) {
      sb.append(r.batchId()).append(',');
      sb.append(r.bizDate()).append(',');
      sb.append(d.type()).append(',');
      sb.append(csv(d.refType())).append(',');
      sb.append(csv(d.refId())).append(',');
      sb.append(num(d.expected())).append(',');
      sb.append(num(d.actual())).append(',');
      sb.append(num(d.diffAmount())).append(',');
      sb.append(d.status()).append(',');
      sb.append(csv(d.detail())).append('\n');
    }
    return sb.toString();
  }

  public static String toJson(ReconReport r) {
    Map<String, Object> m = new LinkedHashMap<>();
    m.put("batchId", r.batchId());
    m.put("bizDate", r.bizDate().toString());
    m.put("status", r.status());
    m.put("triggerType", r.triggerType());
    m.put("startedAt", String.valueOf(r.startedAt()));
    m.put("finishedAt", String.valueOf(r.finishedAt()));
    m.put("diffCount", r.diffCount());
    List<Map<String, Object>> ds = new ArrayList<>();
    for (ReconDiff d : r.diffs()) {
      Map<String, Object> o = new LinkedHashMap<>();
      o.put("diffType", d.type().name());
      o.put("refType", d.refType());
      o.put("refId", d.refId());
      o.put("expected", d.expected());
      o.put("actual", d.actual());
      o.put("diffAmount", d.diffAmount());
      o.put("status", d.status());
      o.put("detail", d.detail());
      ds.add(o);
    }
    m.put("diffs", ds);
    try {
      return MAPPER.writerWithDefaultPrettyPrinter().writeValueAsString(m);
    } catch (Exception e) {
      throw new IllegalStateException(e);
    }
  }

  private static String num(Long v) {
    return v == null ? "" : v.toString();
  }

  private static String csv(String s) {
    if (s == null) {
      return "";
    }
    // 防 CSV 公式注入:以 = + - @ 开头时前置单引号
    String v = s;
    if (!v.isEmpty() && "=+-@".indexOf(v.charAt(0)) >= 0) {
      v = "'" + v;
    }
    if (v.contains(",") || v.contains("\"") || v.contains("\n")) {
      v = "\"" + v.replace("\"", "\"\"") + "\"";
    }
    return v;
  }
}
