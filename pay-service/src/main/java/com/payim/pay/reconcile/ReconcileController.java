package com.payim.pay.reconcile;

import java.nio.charset.StandardCharsets;
import java.time.Clock;
import java.time.LocalDate;
import java.time.ZoneId;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.format.annotation.DateTimeFormat;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;
import org.springframework.web.bind.annotation.ExceptionHandler;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

/**
 * 对账内部接口(仅内部网络使用,网关不得对外暴露 /internal/**)。
 *
 * <p>项目暂无鉴权模块,生产部署必须在网络层限制访问。
 */
@RestController
@ConditionalOnProperty(name = "payim.reconcile.enabled", havingValue = "true")
@RequestMapping("/internal/reconcile")
public class ReconcileController {
  private final ReconciliationService service;
  private final Clock clock;

  public ReconcileController(ReconciliationService service, Clock clock) {
    this.service = service;
    this.clock = clock;
  }

  /** 手动触发。bizDate 缺省为昨日(Asia/Shanghai)。 */
  @PostMapping(value = "/run", produces = MediaType.APPLICATION_JSON_VALUE)
  public String run(
      @RequestParam(required = false) @DateTimeFormat(iso = DateTimeFormat.ISO.DATE)
          LocalDate bizDate) {
    LocalDate d =
        bizDate != null
            ? bizDate
            : LocalDate.now(clock.withZone(ZoneId.of("Asia/Shanghai"))).minusDays(1);
    return ReconExporter.toJson(service.run(d, "MANUAL"));
  }

  @GetMapping(value = {"/batches/{id}", "/batches/{id}/report.json"})
  public ResponseEntity<String> json(@PathVariable long id) {
    return service
        .report(id)
        .map(
            r ->
                ResponseEntity.ok()
                    .contentType(MediaType.APPLICATION_JSON)
                    .body(ReconExporter.toJson(r)))
        .orElse(ResponseEntity.notFound().build());
  }

  @GetMapping("/batches/{id}/report.csv")
  public ResponseEntity<byte[]> csv(@PathVariable long id) {
    return service
        .report(id)
        .map(
            r ->
                ResponseEntity.ok()
                    .header(
                        HttpHeaders.CONTENT_DISPOSITION,
                        "attachment; filename=\"recon-" + r.bizDate() + ".csv\"")
                    .contentType(new MediaType("text", "csv", StandardCharsets.UTF_8))
                    .body(ReconExporter.toCsv(r).getBytes(StandardCharsets.UTF_8)))
        .orElse(ResponseEntity.notFound().build());
  }

  @ExceptionHandler(ReconException.class)
  ResponseEntity<String> conflict(ReconException e) {
    return ResponseEntity.status(HttpStatus.CONFLICT).body(e.getMessage());
  }
}
