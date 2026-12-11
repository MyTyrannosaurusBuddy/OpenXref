# OpenXref Tomcat 反向代理部署安全契约

`ProxyServlet` 只是把 `/openxref` 转发到本机 OpenXref Rust 服务，**不做认证或
授权**。是否允许访问必须由部署边界决定。

## 1. 两种部署模式

### 公开源码 demo（opt-in）

- 仅索引已获授权公开发布的开源语料（例如 XNU）；
- 明确接受匿名读取 `/api/v1/search`、`/api/v1/file`、`/api/v1/xref`、
  `/api/v1/refs`；
- 仍建议限制请求速率和并发，并只暴露只读方法。

### 私有源码部署（必须鉴权）

- 在 Tomcat 之前的上游网关做认证（OIDC/SAML/Basic/mTLS 均可），或配置
  Tomcat Realm + `security-constraint`；
- 未授权请求必须在网关/容器层得到 401/403，不能依赖 Rust 服务只绑定
  `127.0.0.1` 作为授权；
- TLS 在网关终止；后端端口不得从公网直达；
- 反向代理只开放本应用需要的路由，不要把它变成通用写代理。

仓库自带的 `web.xml` 不声明认证，因为不同环境的 Realm 不同；私有部署必须在
自己的覆盖配置中加访问控制。公开 demo 可以选择不加，但应明确记录这是
opt-in 的公开语料。

## 2. 代理当前边界

- 方法白名单：`GET`、`HEAD`、`OPTIONS`；其他方法返回 405，不转发请求体。
- 连接超时 10s，读取超时 120s。
- 后端 5xx 的响应体统一替换为 `OpenXref backend error`；详细异常只写
  Tomcat 日志，不回传客户端。
- 请求/响应体大小、速率和并发上限应在网关或容器层配置。

## 3. 验收方法（脱敏记录）

在授权测试环境执行，不记录真实内网地址、账号或私有源码内容：

1. 未带凭证访问 `/openxref/api/v1/file?path=...`，期望网关/容器返回
   401/403。
2. 带有效凭证访问同一 URL，期望 200 且内容正常。
3. 从公网/非授权网段直接访问 Rust 后端端口，期望连接失败或不可达。
4. 构造后端 5xx（例如临时停止后端），确认客户端只看到
   `OpenXref backend error`，详细堆栈只在服务端日志。
5. 发送 `POST`/`PUT`，确认返回 405 且不会被转发。

若当前部署只是公开开源语料 demo，在部署记录中写明“公开 demo，匿名读取为
预期行为”即可；一旦加入私有源码，上述 1–5 必须先完成。

## 4. 构建与挂载

```powershell
# 从目标 Tomcat 版本复制 servlet-api.jar 到 output/deploy/servlet-api.jar
.\deploy\tomcat-proxy\build.ps1
# 将 output/deploy/openxref.war 放入 Tomcat 的 webapps/（autoDeploy=true）
```

Servlet 默认转发到 `http://127.0.0.1:7891`，可用
`-Dopenxref.target=http://127.0.0.1:<port>` 覆盖。context 会去掉 `/openxref`
前缀；前端用 `npm run build:openxref` 构建，资源与 API 都保持在 `${context}/`
下。
