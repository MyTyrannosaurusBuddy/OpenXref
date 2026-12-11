# Tomcat reverse proxy for `/openxref`

The production OpenGrok host serves Tomcat on port 8080 and the public
`openresty` entry forwards every path to that port. OpenXref runs as a
separate Rust process on `127.0.0.1:7891`, so this small servlet mounts it
under the `/openxref` context.

Build the WAR locally:

```powershell
# Copy Tomcat's Servlet API jar once (matches the server's Tomcat version).
scp wangxiaojian3@10.227.192.155:/home/wangxiaojian3/opengrok/apache-tomcat-10.1.61/lib/servlet-api.jar output/deploy/servlet-api.jar

# Build output/deploy/openxref.war
.\deploy\tomcat-proxy\build.ps1
```

Deploy by copying `openxref.war` into Tomcat's `webapps/`. Tomcat has
`autoDeploy=true`, so it should deploy without a restart. The context strips
`/openxref` before forwarding, and the UI is built with
`npm run build:openxref` so its assets and API calls stay under that prefix.

The target is configurable with `-Dopenxref.target=http://127.0.0.1:7891`
in `CATALINA_OPTS`, but the default is already correct for this host.
