# 自托管云中继

适用于有独立 HTTPS 域名和可信服务器的用户。电脑主动连出 WSS，手机使用浏览器。中继仅在内存中维护在线连接，不保存业务数据、离线队列或访问日志。每台电脑同时一张活动二维码，换码不影响已批准的其他手机。

## 安装与登记

1. 在电脑「远程连接 → 云中继」填写独立的 HTTPS 来源（例如 `https://relay.example.com`，可带端口），保存后会自动连接。若服务器尚未登记电脑，在连接失败后复制登记信息。内容是主机 ID 到密钥 SHA-256 摘要的 JSON。原始密钥由当前 Windows 用户的 DPAPI 保护，更改地址后重新登记。不要把二维码、扫码链接或本地凭据文件发送给管理员。
2. 在 Linux systemd 主机准备受信的 Node 22、npm、curl、ss 和 runuser。从完整源码目录运行 `sudo sh tools/nx-relay/install.sh https://relay.example.com`。确保 sudo 的 PATH 含相同 Node 和 npm。脚本复制独立 Node，使用锁文件安装 ws，优先使用 npm 缓存。把登记信息合并至 `/opt/nx-relay/etc/hosts.json`，保持 root:nx-relay、0640，以 `sudo systemctl kill --kill-whom=main --signal=HUP nx-relay` 重新读取。空对象拒绝所有主机，移除或替换条目会断开对应连接。非法表保留上一次有效配置。
3. 设置 DNS、可信证书和 443 入口，按 Caddyfile.example 或 nginx.example 配置专用站点。关闭访问、错误明细和调试日志，禁用缓存及请求体落盘。仅由可信反代覆盖 X-NX-Client-IP，中继忽略转发链。检查环回 `http://127.0.0.1:18767/healthz` 返回 ok，外网不能直连该端口或健康页。在桌面选择「云中继」后自动连接并显示二维码，扫码并比对两端确认码。

环境变量 NX_ORIGIN 必填，NX_HOSTS、NX_PUBLIC、NX_BIND、NX_PORT 默认分别为 hosts.json、public、127.0.0.1、18767。更改监听地址时同步调整反代和服务隔离。public 仅包含同版本手机页面和 tokens.css。升级重新运行安装脚本，保留登记表和环境文件。手机选窗需要同步更新 /opt/nx-relay 当前版本的 public 静态文件，旧页面仍会等待电脑授权单个窗口。回退用 `sudo sh tools/nx-relay/install.sh --rollback`。脚本不修改 DNS、防火墙或反代。

## 连接与信任

- 扫码路径含随机主机 ID 和一次性路由槽。票据、扫码密钥只在片段中，页面立即清除片段。固定手机页面和电脑对业务载荷使用 HKDF-SHA256 与 AES-256-GCM。HTTP 请求按槽单调计数并加入随机值，写操作需短时一次性挑战。每条 WS 重新挑战并按方向计数。主线使用 nx.relay.v1 二进制 JSON 数组，画面通过独立的一次性附线传递二进制密文。
- 仅留存转发密文的服务端无法解密或伪造写入。云端可见 IP、路径、时序和密封 Cookie。电脑还检查会话、批准权限、CSRF 和挑战。能替换网页的运营者可以窃取扫码密钥，务必信任页面提供者。请勿共用其他应用的来源。系统交换区、代理和崩溃转储需单独管理。
- 手机切网不依赖固定公网 IP，配对证明绑定扫码密钥对应的槽。短断仅恢复已批准会话，在手机上重新选择窗口即可查看。断线时已受理的操作可能完成，请回电脑核实，客户端不会自动重放。刷新、换浏览器、换内嵌容器或电脑程序重启后需重新扫码。
- 默认上限为 16 台电脑、32 路控制、4 路视频、128 个在途 HTTP，每台电脑最多 4 路控制、1 路画面、8 个 HTTP。控制和 HTTP 下行各限 32 KiB，超大账号集需在上线前验证。画面逐帧确认，含认证标签最多 256 KiB。容量上限不代表实测吞吐。

## 共享入口上线验收

- [ ] 记录原配置哈希、PID、证书、端口、站点可用性、WS 与长连接数量。默认 Caddy 配置重载会断开所有现有代理 WS 一次，回滚再断一次。不能中断时先排空或使用独立入口。stream_close_delay 需要事先修改旧站点。
- [ ] 不启动第二个 443。候选配置仅追加新站点，生产仅运行 caddy adapt。需要 validate 时隔离 XDG_DATA_HOME、XDG_CONFIG_HOME 与端口。先用隔离实例检查 503、413、跨站拒绝、WS 静默三分钟和证书链。
- [ ] admin off 时不用 caddy reload。先确认 caddy run 按文件启动，未使用 --resume、API 或更换适配器，日志无信号重载禁用警告。仅向已确认的主进程发送 SIGUSR1，核对证书、旧站点及其他端口，不能只看退出码。失败恢复原配置并重新验证，信号无效时安排维护窗口。
- [ ] 在授权环境测试移动网络切换、锁屏、休眠、2 Mbps 弱网、四路负载、RSS 和断线回收。共享实例仍共享出口、文件描述符及前置代理容量。

## 本地测试

在 tools/nx-relay 执行 `npm ci --ignore-scripts`，回到仓库根目录设置 NX_RELAY_E2E=1 与 NX_BROWSER 为 Chromium 可执行文件路径。运行 `py -B -m unittest discover -s tests -p "test_remote_relay*.py"`。测试用临时 TLS 转发器和临时证书，Chromium 仅放行该公钥，不写系统信任库。
