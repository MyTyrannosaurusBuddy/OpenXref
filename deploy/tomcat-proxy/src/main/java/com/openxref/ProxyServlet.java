package com.openxref;

import jakarta.servlet.http.HttpServlet;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.Enumeration;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Minimal reverse proxy for mounting one or more OpenXref projects under a
 * Tomcat context such as /openxref. Requests are routed by the first path
 * segment: /openxref/xnu/... -> the xnu backend, /openxref/ -> project list.
 */
public final class ProxyServlet extends HttpServlet {
    private static final long serialVersionUID = 1L;

    /**
     * Ordered project name -> backend base URL. Configure with
     * -Dopenxref.projects="xnu=http://127.0.0.1:7891;other=http://127.0.0.1:7892".
     */
    private static final Map<String, String> PROJECTS = loadProjects();
    /** Explicit legacy target for old /openxref/?path=... links. Empty = never guess. */
    private static final String LEGACY_PROJECT = legacyProject(
            PROJECTS, System.getProperty("openxref.legacyProject", ""));
    private static final int CONNECT_TIMEOUT_MS = 10_000;
    private static final int READ_TIMEOUT_MS = 120_000;
    private static final int BUFFER_SIZE = 64 * 1024;

    static String legacyProject(Map<String, String> projects, String requested) {
        String legacy = requested == null ? "" : requested.trim();
        return projects.containsKey(legacy) ? legacy : "";
    }

    /**
     * Parse `name=http://host:port[;name=...]`. Invalid, duplicate or unsafe
     * entries are ignored rather than installed under a surprising identity.
     * Exposed for the routing smoke test.
     */
    static Map<String, String> parseProjects(String spec) {
        Map<String, String> projects = new LinkedHashMap<>();
        if (spec == null) {
            return projects;
        }
        String[] parts = spec.trim().split("[,;]");
        for (int i = 0; i < parts.length; i++) {
            String part = parts[i];
            int eq = part.indexOf('=');
            if (eq <= 0 || eq == part.length() - 1) {
                warn("ignoring invalid project mapping entry " + (i + 1));
                continue;
            }
            String name = part.substring(0, eq).trim();
            String base = part.substring(eq + 1).trim();
            if (!name.matches("[A-Za-z0-9._-]+")
                    || name.equals(".")
                    || name.contains("..")
                    || base.isEmpty()) {
                warn("ignoring invalid project mapping entry " + (i + 1));
                continue;
            }
            try {
                URL url = new URL(base);
                String scheme = url.getProtocol();
                if ((!scheme.equals("http") && !scheme.equals("https"))
                        || url.getHost() == null
                        || url.getHost().isEmpty()
                        || url.getUserInfo() != null
                        || url.getQuery() != null
                        || url.getRef() != null) {
                    warn("ignoring invalid project backend for '" + name + "'");
                    continue;
                }
            } catch (Exception ignored) {
                warn("ignoring invalid project backend for '" + name + "'");
                continue;
            }
            // First definition wins; a later duplicate must not silently
            // re-point an already published project name.
            if (projects.putIfAbsent(name, trimSlash(base)) != null) {
                warn("duplicate project '" + name + "' ignored");
            }
        }
        return projects;
    }

    private static void warn(String message) {
        System.err.println("openxref proxy: " + message);
    }

    private static Map<String, String> loadProjects() {
        return loadProjects(
                System.getProperty("openxref.projects", ""),
                System.getProperty("openxref.target", "http://127.0.0.1:7891"));
    }

    /**
     * Empty/absent `openxref.projects` keeps the single-project legacy target.
     * A non-empty configuration with no valid entries must fail startup: it
     * must never silently route to a possibly different corpus.
     */
    static Map<String, String> loadProjects(String spec, String target) {
        String trimmed = spec == null ? "" : spec.trim();
        if (!trimmed.isEmpty()) {
            Map<String, String> projects = parseProjects(trimmed);
            if (projects.isEmpty()) {
                throw new IllegalStateException(
                        "openxref.projects is set but contains no valid project mapping");
            }
            return projects;
        }
        Map<String, String> fallback = parseProjects("xnu=" + target);
        if (fallback.isEmpty()) {
            // Never install an unvalidated target.
            throw new IllegalStateException(
                    "openxref.target must be an http(s) base URL without query");
        }
        return fallback;
    }

    private static String trimSlash(String value) {
        String out = value;
        while (out.endsWith("/")) {
            out = out.substring(0, out.length() - 1);
        }
        return out;
    }

    private void serveLanding(
            HttpServletResponse resp,
            String context,
            String method,
            String notice) throws IOException {
        resp.setStatus(HttpServletResponse.SC_OK);
        resp.setContentType("text/html; charset=utf-8");
        resp.setCharacterEncoding("UTF-8");
        StringBuilder links = new StringBuilder();
        StringBuilder names = new StringBuilder();
        for (String name : PROJECTS.keySet()) {
            links.append("<li><a href=\"")
                    .append(escapeHtml(context + "/" + name + "/"))
                    .append("\">")
                    .append(escapeHtml(name))
                    .append("</a><span id=\"stat-")
                    .append(escapeHtml(name))
                    .append("\">loading…</span></li>");
            if (names.length() > 0) {
                names.append(',');
            }
            names.append(jsString(context + "/" + name + "/"));
        }
        String html = "<!doctype html><html><head><meta charset=\"utf-8\">"
                + "<title>OpenXref projects</title>"
                + "<style>body{font-family:system-ui,sans-serif;max-width:860px;margin:48px auto;"
                + "padding:0 20px;color:#1f2328;background:#f6f8fa}h1{font-size:24px}"
                + "ul{list-style:none;padding:0}li{display:flex;gap:24px;align-items:baseline;"
                + "padding:12px 0;border-bottom:1px solid #d8dee4}a{font-weight:600;"
                + "color:#0969da;text-decoration:none}span{color:#57606a;font-size:14px}"
                + "code{background:#eaeef2;padding:2px 6px;border-radius:4px}</style></head><body>"
                + "<h1>OpenXref projects</h1>"
                + (notice == null || notice.isEmpty()
                        ? ""
                        : "<p class=\"notice\">" + escapeHtml(notice) + "</p>")
                + "<p>选择项目进入代码搜索与交叉引用。</p><ul>"
                + links
                + "</ul><p><code>/openxref/&lt;project&gt;/</code> 是项目入口；"
                + "多项目时同一页面会列出所有已部署项目。</p><script>"
                + "const projects=[" + names + "];"
                + "for(const base of projects){"
                + "fetch(base+'api/v1/stats').then(r=>r.ok?r.json():null).then(s=>{"
                + "if(!s)return;const el=document.getElementById('stat-'+base.split('/').filter(Boolean).pop());"
                + "if(el)el.textContent=s.indexed_files+' files · '+s.symbols+' symbols · '+s.refs+' refs · '+s.generation;"
                + "}).catch(()=>{});}"
                + "</script></body></html>";
        if (!"HEAD".equals(method)) {
            resp.getWriter().write(html);
        }
    }

    private static String escapeHtml(String value) {
        return value.replace("&", "&amp;")
                .replace("<", "&lt;")
                .replace(">", "&gt;")
                .replace("\"", "&quot;");
    }

    private static String jsString(String value) {
        return "\"" + value.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }

    @Override
    protected void service(HttpServletRequest req, HttpServletResponse resp)
            throws IOException {
        // This proxy exposes read-only source/index APIs. Do not turn it into
        // a generic write proxy.
        String method = req.getMethod();
        if (!method.equals("GET") && !method.equals("HEAD") && !method.equals("OPTIONS")) {
            resp.setStatus(HttpServletResponse.SC_METHOD_NOT_ALLOWED);
            resp.setHeader("Allow", "GET, HEAD, OPTIONS");
            return;
        }
        final String context = req.getContextPath();
        String uri = req.getRequestURI();
        if (uri.equals(context)) {
            // Keep the redirect scheme-relative. Tomcat sits behind TLS
            // termination and would otherwise emit an absolute http:// URL.
            String query = req.getQueryString();
            String location = context + "/";
            if (query != null && isLegacyQuery(query) && !LEGACY_PROJECT.isEmpty()) {
                location = context + "/" + LEGACY_PROJECT + "/?" + query;
            } else if (query != null) {
                location = context + "/?" + query;
            }
            resp.setStatus(HttpServletResponse.SC_FOUND);
            resp.setHeader("Location", location);
            return;
        }
        String path = uri.substring(context.length());
        if (path.isEmpty()) {
            path = "/";
        }
        String query = req.getQueryString();

        if (path.equals("/")) {
            // Old links are migrated only through an explicit legacy mapping.
            if (query != null && isLegacyQuery(query) && !LEGACY_PROJECT.isEmpty()) {
                resp.setStatus(HttpServletResponse.SC_FOUND);
                resp.setHeader(
                        "Location",
                        context + "/" + LEGACY_PROJECT + "/?" + query);
                return;
            }
            serveLanding(
                    resp,
                    context,
                    method,
                    query != null && isLegacyQuery(query)
                            ? "旧链接未配置 legacy 项目，请从下面选择项目。"
                            : "");
            return;
        }

        String restPath = path.substring(1);
        int slash = restPath.indexOf('/');
        String project = slash < 0 ? restPath : restPath.substring(0, slash);
        String rest = slash < 0 ? "/" : restPath.substring(slash);
        String base = PROJECTS.get(project);
        if (base == null) {
            resp.sendError(HttpServletResponse.SC_NOT_FOUND, "unknown project");
            return;
        }
        if (slash < 0) {
            resp.setStatus(HttpServletResponse.SC_FOUND);
            resp.setHeader(
                    "Location",
                    context + "/" + project + "/" + (query == null ? "" : "?" + query));
            return;
        }

        URL target = new URL(base + rest + (query == null ? "" : "?" + query));

        HttpURLConnection conn = (HttpURLConnection) target.openConnection();
        conn.setInstanceFollowRedirects(false);
        conn.setConnectTimeout(CONNECT_TIMEOUT_MS);
        conn.setReadTimeout(READ_TIMEOUT_MS);

        try {
            conn.setRequestMethod(req.getMethod());

            Enumeration<String> headerNames = req.getHeaderNames();
            if (headerNames != null) {
                while (headerNames.hasMoreElements()) {
                    String name = headerNames.nextElement();
                    if (isHopByHop(name) || name.equalsIgnoreCase("host")
                            || name.equalsIgnoreCase("content-length")) {
                        continue;
                    }
                    Enumeration<String> values = req.getHeaders(name);
                    while (values.hasMoreElements()) {
                        conn.addRequestProperty(name, values.nextElement());
                    }
                }
            }
            conn.setRequestProperty("X-Forwarded-Prefix", context + "/" + project);

            int status = conn.getResponseCode();
            resp.setStatus(status);
            resp.setBufferSize(BUFFER_SIZE);

            for (Map.Entry<String, List<String>> entry : conn.getHeaderFields().entrySet()) {
                String name = entry.getKey();
                if (name == null || isHopByHop(name)
                        || name.equalsIgnoreCase("content-length")
                        || (status >= 500 && (name.equalsIgnoreCase("content-type")
                                || name.equalsIgnoreCase("content-encoding")))) {
                    continue;
                }
                for (String value : entry.getValue()) {
                    resp.addHeader(name, value);
                }
            }
            long length = conn.getContentLengthLong();
            if (length >= 0 && status < 500) {
                resp.setContentLengthLong(length);
            }

            if (!method.equals("HEAD")) {
                if (status >= 500) {
                    // Known busy and generic backend failures stay machine
                    // readable, while never forwarding the backend's internal
                    // exception text or unsafe entity headers.
                    if (status == HttpServletResponse.SC_SERVICE_UNAVAILABLE) {
                        writeJsonError(
                                resp,
                                status,
                                "OpenXref backend busy",
                                "busy",
                                true);
                    } else {
                        writeJsonError(
                                resp,
                                status,
                                "OpenXref backend error",
                                "backend_error",
                                false);
                    }
                } else {
                    InputStream in = status >= 400 ? conn.getErrorStream() : conn.getInputStream();
                    if (in != null) {
                        try (InputStream body = in; OutputStream out = resp.getOutputStream()) {
                            copy(body, out);
                        }
                    }
                }
            }
            resp.flushBuffer();
        } catch (IOException e) {
            logProxyFailure("OpenXref backend proxy failure", e);
            if (!resp.isCommitted()) {
                resp.reset();
                writeJsonError(
                        resp,
                        HttpServletResponse.SC_BAD_GATEWAY,
                        "OpenXref backend unavailable",
                        "backend_unavailable",
                        true);
            }
        } finally {
            conn.disconnect();
        }
    }

    private void logProxyFailure(String message, Throwable error) {
        if (getServletConfig() != null) {
            log(message, error);
        } else {
            // Direct invocation (routing smoke tests) has no ServletContext.
            System.err.println("openxref proxy: " + message + ": " + error);
        }
    }

    private static void writeJsonError(
            HttpServletResponse resp,
            int status,
            String message,
            String code,
            boolean retryable) throws IOException {
        resp.setStatus(status);
        resp.setContentType("application/json; charset=utf-8");
        resp.setCharacterEncoding("UTF-8");
        resp.getWriter().write(
                "{\"error\":\"" + message + "\",\"code\":\"" + code
                        + "\",\"retryable\":" + retryable + "}");
    }

    private static boolean isLegacyQuery(String query) {
        return query.contains("path=") || query.contains("q=");
    }

    private static boolean isHopByHop(String name) {
        return name.equalsIgnoreCase("connection")
                || name.equalsIgnoreCase("keep-alive")
                || name.equalsIgnoreCase("proxy-authenticate")
                || name.equalsIgnoreCase("proxy-authorization")
                || name.equalsIgnoreCase("te")
                || name.equalsIgnoreCase("trailer")
                || name.equalsIgnoreCase("transfer-encoding")
                || name.equalsIgnoreCase("upgrade");
    }

    private static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[BUFFER_SIZE];
        int n;
        while ((n = in.read(buffer)) >= 0) {
            out.write(buffer, 0, n);
        }
    }
}
