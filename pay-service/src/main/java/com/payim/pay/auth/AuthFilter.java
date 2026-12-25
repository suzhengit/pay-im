package com.payim.pay.auth;

import com.fasterxml.jackson.databind.ObjectMapper;
import com.payim.pay.api.ApiError;
import jakarta.servlet.FilterChain;
import jakarta.servlet.ServletException;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import org.springframework.http.MediaType;
import org.springframework.web.filter.OncePerRequestFilter;
import org.springframework.web.util.UrlPathHelper;

/**
 * 默认拒绝的鉴权过滤器。
 *
 * <ul>
 *   <li>{@code /actuator/health} 公开(只暴露 UP/DOWN)。
 *   <li>{@code /internal/**} 只认 {@code X-Internal-Key}(服务间密钥,常量时间比较);未配置密钥时一律拒绝。用户 JWT 不能访问内部接口。
 *   <li>其余所有路径要求 {@code Authorization: Bearer <JWT>},uid 取自令牌的 {@code sub},存入请求属性 {@link
 *       #UID_ATTR}。客户端自报的 {@code X-User-Id} 不被读取。
 * </ul>
 *
 * 路径用与 Spring MVC 相同的 {@link UrlPathHelper} 解析(去分号参数、解码、合并重复斜杠),避免过滤器与路由对同一 URL 理解不一致造成绕过。
 */
public class AuthFilter extends OncePerRequestFilter {
  public static final String UID_ATTR = "payim.auth.uid";
  public static final String INTERNAL_KEY_HEADER = "X-Internal-Key";

  private static final ObjectMapper JSON = new ObjectMapper();
  private static final UrlPathHelper PATHS = new UrlPathHelper();

  private final JwtVerifier verifier;
  private final byte[] internalKey; // 空表示内部接口整体关闭

  public AuthFilter(JwtVerifier verifier, String internalKey) {
    this.verifier = verifier;
    this.internalKey =
        internalKey == null || internalKey.isBlank()
            ? new byte[0]
            : internalKey.getBytes(StandardCharsets.UTF_8);
  }

  @Override
  protected boolean shouldNotFilterAsyncDispatch() {
    return false;
  }

  @Override
  protected void doFilterInternal(
      HttpServletRequest req, HttpServletResponse res, FilterChain chain)
      throws ServletException, IOException {
    String path = PATHS.getPathWithinApplication(req);
    if (hasDotSegmentOrBackslash(path)) {
      // 路径遍历写法("/api/../internal")直接拒绝,不依赖各层对 ".." 的处理是否一致。
      deny(res, HttpServletResponse.SC_BAD_REQUEST, "BAD_REQUEST");
      return;
    }
    if (path.equals("/actuator/health") || path.startsWith("/actuator/health/")) {
      chain.doFilter(req, res);
      return;
    }
    if (path.equals("/internal") || path.startsWith("/internal/")) {
      String presented = req.getHeader(INTERNAL_KEY_HEADER);
      if (internalKey.length == 0 || presented == null) {
        deny(res, HttpServletResponse.SC_FORBIDDEN, "FORBIDDEN");
        return;
      }
      if (!MessageDigest.isEqual(presented.getBytes(StandardCharsets.UTF_8), internalKey)) {
        deny(res, HttpServletResponse.SC_FORBIDDEN, "FORBIDDEN");
        return;
      }
      chain.doFilter(req, res);
      return;
    }
    String authz = req.getHeader("Authorization");
    if (authz == null || !authz.regionMatches(true, 0, "Bearer ", 0, 7)) {
      deny(res, HttpServletResponse.SC_UNAUTHORIZED, "UNAUTHORIZED");
      return;
    }
    long uid;
    try {
      uid = verifier.verify(authz.substring(7).trim());
    } catch (AuthException e) {
      logger.debug("auth rejected: " + e.getMessage());
      deny(res, HttpServletResponse.SC_UNAUTHORIZED, "UNAUTHORIZED");
      return;
    }
    req.setAttribute(UID_ATTR, uid);
    chain.doFilter(req, res);
  }

  private static boolean hasDotSegmentOrBackslash(String path) {
    if (path.indexOf('\\') >= 0) {
      return true;
    }
    for (String seg : path.split("/", -1)) {
      if (seg.equals("..") || seg.equals(".")) {
        return true;
      }
    }
    return false;
  }

  private static void deny(HttpServletResponse res, int status, String code) throws IOException {
    res.setStatus(status);
    if (status == HttpServletResponse.SC_UNAUTHORIZED) {
      res.setHeader("WWW-Authenticate", "Bearer");
    }
    res.setContentType(MediaType.APPLICATION_JSON_VALUE);
    res.setCharacterEncoding("UTF-8");
    // 不区分失败原因,避免给攻击者提供探测信息。
    res.getWriter().write(JSON.writeValueAsString(new ApiError(code, "authentication required")));
  }
}
