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
import java.util.List;
import java.util.Map;

/**
 * Minimal reverse proxy for mounting OpenXref under a Tomcat context such as
 * /openxref. The context path is stripped before forwarding to the local
 * OpenXref server, so the server itself stays prefix-agnostic.
 */
public final class ProxyServlet extends HttpServlet {
    private static final long serialVersionUID = 1L;

    private static final String TARGET =
            System.getProperty("openxref.target", "http://127.0.0.1:7891");
    private static final int CONNECT_TIMEOUT_MS = 10_000;
    private static final int READ_TIMEOUT_MS = 120_000;
    private static final int BUFFER_SIZE = 64 * 1024;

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
        URL target = new URL(TARGET + path + (query == null ? "" : "?" + query));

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
            conn.setRequestProperty("X-Forwarded-Prefix", context);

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
