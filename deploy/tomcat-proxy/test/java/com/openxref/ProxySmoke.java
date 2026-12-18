package com.openxref;

import com.sun.net.httpserver.HttpServer;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.io.OutputStreamWriter;
import java.io.PrintWriter;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Routing smoke test for ProxyServlet with two real loopback backends.
 * Run with `legacy` or `no-legacy` (the legacy mapping is initialized once).
 */
public final class ProxySmoke {
    private static final String CONTEXT = "/openxref";

    public static void main(String[] args) throws Exception {
        String mode = args.length == 0 ? "legacy" : args[0];
        check(mode.equals("legacy") || mode.equals("no-legacy"), "bad mode");

        List<String> seenA = Collections.synchronizedList(new ArrayList<>());
        List<String> seenB = Collections.synchronizedList(new ArrayList<>());
        HttpServer a = startBackend("A", seenA);
        HttpServer b = startBackend("B", seenB);
        int downPort;
        try (ServerSocket socket = new ServerSocket(0)) {
            downPort = socket.getLocalPort();
        }
        try {
            System.setProperty(
                    "openxref.projects",
                    "xnu=http://127.0.0.1:" + a.getAddress().getPort()
                            + "/;other=http://127.0.0.1:" + b.getAddress().getPort()
                            + ";down=http://127.0.0.1:" + downPort);
            System.setProperty(
                    "openxref.legacyProject", mode.equals("legacy") ? "xnu" : "");
            ProxyServlet servlet = new ProxyServlet();
            checkParseProjects();

            Response r = call(servlet, "GET", "/openxref/xnu/api/v1/stats", "snapshot_id=s1");
            check(r.status == 200, "xnu stats status " + r.status);
            check(r.text().contains("A GET /api/v1/stats?snapshot_id=s1"), "xnu routing: " + r.text());
            check(!r.text().contains("B "), "xnu leaked into other backend");

            r = call(servlet, "GET", "/openxref/other/api/v1/xref", "symbol_id=1&snapshot_id=s2");
            check(r.status == 200, "other xref status " + r.status);
            check(r.text().contains("B GET /api/v1/xref?symbol_id=1&snapshot_id=s2"),
                    "other routing: " + r.text());
            check(!r.text().contains("A "), "other leaked into xnu backend");

            // Health readiness uses HTTP 200 even when degraded; the proxy must
            // pass the JSON body through without turning it into an error page.
            r = call(servlet, "GET", "/openxref/xnu/api/v1/health", null);
            check(r.status == 200, "xnu health status " + r.status);
            check(r.text().contains("A GET /api/v1/health"), "health routing: " + r.text());
            check(r.header("Content-Type") != null
                            && r.header("Content-Type").startsWith("application/json"),
                    "health content type " + r.header("Content-Type"));

            // Same asset path on two projects resolves to the owning backend.
            r = call(servlet, "GET", "/openxref/xnu/", null);
            check(r.text().contains("A GET /"), "xnu entry: " + r.text());
            r = call(servlet, "GET", "/openxref/xnu/assets/index-abc.js", null);
            check(r.text().contains("A GET /assets/index-abc.js"), "xnu asset: " + r.text());
            r = call(servlet, "GET", "/openxref/other/assets/index-abc.js", null);
            check(r.text().contains("B GET /assets/index-abc.js"), "other asset: " + r.text());

            int before = seenA.size() + seenB.size();
            r = call(servlet, "GET", "/openxref/missing/x", null);
            check(r.status == 404, "unknown project should be 404, got " + r.status);
            check(seenA.size() + seenB.size() == before, "unknown project hit a backend");

            r = call(servlet, "POST", "/openxref/xnu/api/v1/search", "q=x");
            check(r.status == 405, "POST should be 405, got " + r.status);
            check(seenA.size() + seenB.size() == before, "POST reached a backend");

            r = call(servlet, "HEAD", "/openxref/xnu/api/v1/stats", null);
            check(r.status == 200, "HEAD status " + r.status);
            check(r.body.size() == 0, "HEAD returned a body");

            r = call(servlet, "GET", "/openxref/xnu/status/503", null);
            check(r.status == 503, "503 status " + r.status);
            check(r.text().contains("\"code\":\"busy\""), "503 code: " + r.text());
            check(r.text().contains("\"retryable\":true"), "503 retryable: " + r.text());
            check(r.text().contains("\"error\":\"OpenXref backend busy\""), "503 body: " + r.text());
            check(!r.text().contains("secret"), "503 leaked backend text");
            check("3".equals(r.header("Retry-After")), "503 retry header " + r.header("Retry-After"));
            check(r.header("Content-Type") != null
                            && r.header("Content-Type").startsWith("application/json"),
                    "503 content type " + r.header("Content-Type"));

            r = call(servlet, "GET", "/openxref/xnu/status/500", null);
            check(r.status == 500, "500 status " + r.status);
            check(r.text().contains("\"code\":\"backend_error\""), "500 code: " + r.text());
            check(r.text().contains("\"retryable\":false"), "500 retryable: " + r.text());
            check(!r.text().contains("secret"), "500 leaked backend text");
            check(r.header("Content-Encoding") == null, "500 kept stale encoding");
            check(r.header("Content-Type") != null
                            && r.header("Content-Type").startsWith("application/json"),
                    "500 content type " + r.header("Content-Type"));

            r = call(servlet, "GET", "/openxref/down/api/v1/stats", null);
            check(r.status == 502, "down status " + r.status);
            check(r.text().contains("\"code\":\"backend_unavailable\""),
                    "down code: " + r.text());
            check(r.text().contains("\"retryable\":true"), "down retryable: " + r.text());

            r = call(servlet, "GET", "/openxref/xnu", "snapshot_id=s1");
            check(r.status == 302, "missing slash status " + r.status);
            check("/openxref/xnu/?snapshot_id=s1".equals(r.header("Location")),
                    "missing slash location " + r.header("Location"));

            r = call(servlet, "GET", "/openxref", "path=src/a.c");
            if (mode.equals("legacy")) {
                check(r.status == 302, "legacy entry status " + r.status);
                check("/openxref/xnu/?path=src/a.c".equals(r.header("Location")),
                        "legacy entry location " + r.header("Location"));
            } else {
                check(r.status == 302, "entry redirect status " + r.status);
                check("/openxref/?path=src/a.c".equals(r.header("Location")),
                        "entry query not preserved: " + r.header("Location"));
            }

            r = call(servlet, "GET", "/openxref/", mode.equals("legacy") ? "q=panic" : null);
            if (mode.equals("legacy")) {
                check(r.status == 302, "legacy root status " + r.status);
                check("/openxref/xnu/?q=panic".equals(r.header("Location")),
                        "legacy root location " + r.header("Location"));
            } else {
                check(r.status == 200, "landing status " + r.status);
                check(r.text().contains("OpenXref projects"), "landing body");
                check(r.text().contains("/openxref/xnu/"), "landing lists xnu");
            }

            // The picker must not silently map an old link to the first entry.
            if (!mode.equals("legacy")) {
                r = call(servlet, "GET", "/openxref/", "path=src/a.c");
                check(r.status == 200, "picker status " + r.status);
                check(r.text().contains("旧链接未配置 legacy 项目"), "picker notice missing");
                check(r.text().contains("/openxref/xnu/"), "picker should still list projects");
            }
        } finally {
            a.stop(0);
            b.stop(0);
        }
        System.out.println("ProxySmoke OK (" + mode + ")");
    }

    private static void checkParseProjects() {
        Map<String, String> ok = ProxyServlet.parseProjects(
                "xnu=http://127.0.0.1:1;other=https://example.test/base/");
        check(ok.size() == 2, "two valid projects");
        check("http://127.0.0.1:1".equals(ok.get("xnu")), "base trimmed");
        check("https://example.test/base".equals(ok.get("other")), "path base trimmed");

        Map<String, String> rejected = ProxyServlet.parseProjects(
                "..=http://127.0.0.1:1;.=http://127.0.0.1:2;"
                        + "bad name=http://127.0.0.1:3;"
                        + "user=http://***@127.0.0.1:5/x;"
                        + "query=http://127.0.0.1:5/?x=1;"
                        + "frag=http://127.0.0.1:6/#x");
        check(rejected.isEmpty(), "invalid projects must be rejected: " + rejected);

        Map<String, String> duplicate = ProxyServlet.parseProjects(
                "xnu=http://127.0.0.1:1;xnu=http://127.0.0.1:2");
        check(duplicate.size() == 1, "duplicate rejected");
        check("http://127.0.0.1:1".equals(duplicate.get("xnu")), "first identity wins");
        check("".equals(ProxyServlet.legacyProject(duplicate, "nope")), "unknown legacy");
        check("xnu".equals(ProxyServlet.legacyProject(duplicate, " xnu ")), "legacy trim");

        // The actual startup entry point: empty config keeps the legacy
        // single-project default, but an explicit invalid config must fail.
        String target = "http://127.0.0.1:7891";
        check(ProxyServlet.loadProjects("", target).size() == 1, "empty config fallback");
        check(ProxyServlet.loadProjects("   ", target).size() == 1, "blank config fallback");
        check(
                ProxyServlet.loadProjects("xnu=http://127.0.0.1:1;other=bad", target)
                        .size() == 1,
                "one valid entry survives");
        expectStartupFailure("xnu=not-a-url", target);
        expectStartupFailure("xnu=ftp://127.0.0.1", target);
        expectStartupFailure("..=http://127.0.0.1:1", target);
    }

    private static void expectStartupFailure(String spec, String target) {
        try {
            ProxyServlet.loadProjects(spec, target);
        } catch (IllegalStateException expected) {
            return;
        }
        throw new AssertionError("expected startup failure for " + spec);
    }

    private static HttpServer startBackend(String name, List<String> seen) throws IOException {
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/", exchange -> {
            String method = exchange.getRequestMethod();
            String uri = exchange.getRequestURI().toString();
            seen.add(method + " " + uri);
            if (uri.startsWith("/status/503")) {
                byte[] body = "secret backend 503".getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().add("Content-Type", "text/plain");
                exchange.getResponseHeaders().add("Retry-After", "3");
                exchange.sendResponseHeaders(503, body.length);
                exchange.getResponseBody().write(body);
                exchange.close();
                return;
            }
            if (uri.startsWith("/status/500")) {
                byte[] body = "secret backend stack trace".getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().add("Content-Type", "text/plain");
                exchange.getResponseHeaders().add("Content-Encoding", "gzip");
                exchange.sendResponseHeaders(500, body.length);
                exchange.getResponseBody().write(body);
                exchange.close();
                return;
            }
            byte[] body = (name + " " + method + " " + uri)
                    .getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().add("Content-Type", "application/json");
            if (method.equals("HEAD")) {
                exchange.sendResponseHeaders(200, -1);
            } else {
                exchange.sendResponseHeaders(200, body.length);
                exchange.getResponseBody().write(body);
            }
            exchange.close();
        });
        server.start();
        return server;
    }

    private static Response call(
            ProxyServlet servlet,
            String method,
            String uri,
            String query) throws Exception {
        Response out = new Response();
        HttpServletRequest req = (HttpServletRequest) Proxy.newProxyInstance(
                ProxySmoke.class.getClassLoader(),
                new Class<?>[] {HttpServletRequest.class},
                new RequestHandler(method, uri, query));
        HttpServletResponse resp = (HttpServletResponse) Proxy.newProxyInstance(
                ProxySmoke.class.getClassLoader(),
                new Class<?>[] {HttpServletResponse.class},
                new ResponseHandler(out));
        servlet.service(req, resp);
        return out;
    }

    private static final class RequestHandler implements InvocationHandler {
        private final String method;
        private final String uri;
        private final String query;

        RequestHandler(String method, String uri, String query) {
            this.method = method;
            this.uri = uri;
            this.query = query;
        }

        @Override
        public Object invoke(Object proxy, Method m, Object[] args) {
            switch (m.getName()) {
                case "getMethod":
                    return method;
                case "getContextPath":
                    return CONTEXT;
                case "getRequestURI":
                    return uri;
                case "getQueryString":
                    return query;
                case "getHeaderNames":
                case "getHeaders":
                    return Collections.emptyEnumeration();
                case "toString":
                    return method + " " + uri;
                case "hashCode":
                    return System.identityHashCode(proxy);
                case "equals":
                    return proxy == args[0];
                default:
                    return defaultValue(m.getReturnType());
            }
        }
    }

    private static final class Response {
        int status = 200;
        final Map<String, List<String>> headers = new LinkedHashMap<>();
        final ByteArrayOutputStream body = new ByteArrayOutputStream();
        private PrintWriter writer;

        PrintWriter writer() {
            if (writer == null) {
                writer = new PrintWriter(
                        new OutputStreamWriter(body, StandardCharsets.UTF_8), true);
            }
            return writer;
        }

        String text() {
            if (writer != null) {
                writer.flush();
            }
            return body.toString(StandardCharsets.UTF_8);
        }

        String header(String name) {
            for (Map.Entry<String, List<String>> e : headers.entrySet()) {
                if (e.getKey().equalsIgnoreCase(name)) {
                    return e.getValue().isEmpty() ? null : e.getValue().get(0);
                }
            }
            return null;
        }
    }

    private static final class ResponseHandler implements InvocationHandler {
        private final Response out;

        ResponseHandler(Response out) {
            this.out = out;
        }

        @Override
        public Object invoke(Object proxy, Method m, Object[] args) {
            switch (m.getName()) {
                case "setStatus":
                    out.status = (Integer) args[0];
                    return null;
                case "sendError":
                    out.status = (Integer) args[0];
                    return null;
                case "setHeader":
                case "addHeader":
                    out.headers
                            .computeIfAbsent((String) args[0], k -> new ArrayList<>())
                            .add(String.valueOf(args[1]));
                    return null;
                case "setContentType":
                    out.headers.put(
                            "Content-Type",
                            new ArrayList<>(List.of(String.valueOf(args[0]))));
                    return null;
                case "setCharacterEncoding":
                    return null;
                case "getWriter":
                    return out.writer();
                case "getOutputStream":
                    return new CapturingStream(out.body);
                case "isCommitted":
                    return false;
                case "reset":
                    out.status = 200;
                    out.headers.clear();
                    out.body.reset();
                    return null;
                case "getCharacterEncoding":
                    return "UTF-8";
                case "getContentType":
                    return null;
                case "toString":
                    return "response";
                case "hashCode":
                    return System.identityHashCode(proxy);
                case "equals":
                    return proxy == args[0];
                default:
                    return defaultValue(m.getReturnType());
            }
        }
    }

    private static final class CapturingStream extends ServletOutputStream {
        private final OutputStream out;

        CapturingStream(OutputStream out) {
            this.out = out;
        }

        @Override
        public void write(int b) throws IOException {
            out.write(b);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            out.write(b, off, len);
        }

        @Override
        public boolean isReady() {
            return true;
        }

        @Override
        public void setWriteListener(WriteListener listener) {
            // Synchronous test stream.
        }
    }

    private static Object defaultValue(Class<?> type) {
        if (type == boolean.class) {
            return false;
        }
        if (type == int.class) {
            return 0;
        }
        if (type == long.class) {
            return 0L;
        }
        if (type == void.class) {
            return null;
        }
        return null;
    }

    private static void check(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    private ProxySmoke() {
    }
}
