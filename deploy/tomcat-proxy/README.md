# OpenXref Tomcat 反向代理部署安全契约

`ProxyServlet` 把 `/openxref/<project>/...` 转发到对应的本机 OpenXref Rust
服务，**不做认证或授权**。是否允许访问必须由部署边界决定。

## 0. 路由与配置

- 项目映射：
  `-Dopenxref.projects="xnu=http://127.0.0.1:7891;other=http://127.0.0.1:7892"`。
- 每个项目必须有独立名字、独立 Rust 进程、独立索引和独立 web bundle；
  代理不会把两个名字合并到同一后端。
- `/openxref/` 是项目选择页；`/openxref/<project>` 会 302 到带斜杠的
  `/openxref/<project>/`，query 保留；未知项目返回 404。
- 项目名只允许 `[A-Za-z0-9._-]`，拒绝 `.`、`..`、重复名字；backend 必须是
  `http(s)` URL，且不能带 userinfo、query 或 fragment。重复名字只保留第一个，
  避免项目重排后悄悄指向另一份语料。显式设置了 `openxref.projects` 但没有
  任何有效条目时启动失败；只有未配置/留空时才回退到
  `openxref.target` 的单项目 `xnu`。
- 旧 `/openxref/api/v1/...` 不再兼容；API 迁移到
  `/openxref/<project>/api/v1/...`。旧 `?path`/`?q` 页面链接见下一条。
- 旧 `/openxref/?path=...` / `?q=...` 只有在显式
  `-Dopenxref.legacyProject=xnu` 时才迁移到该项目；未配置时显示项目选择页，
  不会按映射顺序猜测。
- 未配置 `openxref.projects` 时兼容旧的单项目
  `-Dopenxref.target=http://127.0.0.1:7891`（只暴露 `xnu`）。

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
- 只转发只读 API/静态资源；不提供请求体转发或写入能力。
- 请求/响应体大小、速率和并发上限应在网关或容器层配置。
- 反向代理本身不是授权边界；私有项目必须在网关或 Tomcat Realm 鉴权。

## 3. 验收方法（脱敏记录）

在授权测试环境执行，不记录真实内网地址、账号或私有源码内容：

1. 未带凭证访问 `/openxref/xnu/api/v1/file?path=...`，期望网关/容器返回
   401/403。
2. 带有效凭证访问同一 URL，期望 200 且内容正常。
3. 从公网/非授权网段直接访问 Rust 后端端口，期望连接失败或不可达。
4. 构造后端 5xx（例如临时停止后端），确认客户端只看到
   `OpenXref backend error`，详细堆栈只在服务端日志。
5. 发送 `POST`/`PUT`，确认返回 405 且不会被转发。
6. 用两个独立 mock 后端跑路由回归：
   `pwsh deploy/tomcat-proxy/test.ps1`。覆盖项目隔离、同名 asset/path、
   未知项目 404、GET/HEAD/405、入口 slash/query、legacy 映射和非法配置。

若当前部署只是公开开源语料 demo，在部署记录中写明“公开 demo，匿名读取为
预期行为”即可；一旦加入私有源码，上述 1–5 必须先完成。

## 4. 构建与挂载

```powershell
# 从目标 Tomcat 版本复制 servlet-api.jar 到 output/deploy/servlet-api.jar
.\deploy\tomcat-proxy\build.ps1

# 项目级 web（每个项目单独构建，base 必须与访问路径一致）
cd web
npm run build:project -- /openxref/xnu/

# 将 output/deploy/openxref.war 放入 Tomcat 的 webapps/（autoDeploy=true）
```

启动 Tomcat 时设置项目映射，例如：

```text
-Dopenxref.projects="xnu=http://127.0.0.1:7891"
-Dopenxref.legacyProject=xnu
```

`/openxref/<project>/api/v1/...` 是项目 API；代理会去掉
`/openxref/<project>` 前缀后转发到该项目的根挂载 Rust 服务。每个项目单独
记录 build/index/runtime identity（见 `deploy/cloud/write-manifest.sh` 的
`OPENXREF_PROJECT`/`OPENXREF_PORT`），不要用一份 manifest 代表多个语料。
