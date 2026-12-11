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
    private static final int CONNECT_TIMEOUT_MS = 10_000;
    private static final int READ_TIMEOUT_MS = 120_000;
    private static final int BUFFER_SIZE = 64 * 1024;

    private static Map<String, String> loadProjects() {
        Map<String, String> projects = new LinkedHashMap<>();
        String spec = System.getProperty("openxref.projects", "").trim();
        if (!spec.isEmpty()) {
            for (String part : spec.split("[,;]")) {
                int eq = part.indexOf('=');
                if (eq <= 0 || eq == part.length() - 1) {
                    continue;
                }
                String name = part.substring(0, eq).trim();
                String base = part.substring(eq + 1).trim();
                if (!name.matches("[A-Za-z0-9._-]+") || base.isEmpty()) {
                    continue;
                }
                projects.put(name, trimSlash(base));
            }
        }
        if (projects.isEmpty()) {
            String target = System.getProperty(
                    "openxref.target", "http://127.0.0.1:7891");
            projects.put("xnu", trimSlash(target));
        }
        return projects;
    }

    private static String trimSlash(String value) {
        String out = value;
        while (out.endsWith("/")) {
            out = out.substring(0, out.length() - 1);
        }
        return out;
    }

    private void serveLanding(
            HttpServletResponse resp, String context, String method) throws IOException {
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
                + "<h1>OpenXref projects</h1><p>选择项目进入代码搜索与交叉引用。</p><ul>"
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
            resp.setStatus(HttpServletResponse.SC_FOUND);
            resp.setHeader("Location", context + "/");
            return;
        }
        String path = uri.substring(context.length());
        if (path.isEmpty()) {
            path = "/";
        }
        String query = req.getQueryString();

        if (path.equals("/")) {
            // Backward-compatible demo links used /openxref/?path=... before
            // projects were introduced. Send them to the first project.
            if (query != null && (query.contains("path=") || query.contains("q="))
                    && !PROJECTS.isEmpty()) {
                String first = PROJECTS.keySet().iterator().next();
                resp.setStatus(HttpServletResponse.SC_FOUND);
                resp.setHeader("Location", context + "/" + first + "/?" + query);
                return;
            }
            serveLanding(resp, context, method);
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
                        || (status >= 500 && name.equalsIgnoreCase("content-type"))) {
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
                    // Do not leak backend exception text or internal details.
                    resp.setContentType("text/plain; charset=utf-8");
                    resp.getWriter().println("OpenXref backend error");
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
            log("OpenXref backend proxy failure", e);
            if (!resp.isCommitted()) {
                resp.reset();
                resp.setStatus(HttpServletResponse.SC_BAD_GATEWAY);
                resp.setContentType("text/plain; charset=utf-8");
                resp.getWriter().println("OpenXref backend unavailable");
            }
        } finally {
            conn.disconnect();
        }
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
