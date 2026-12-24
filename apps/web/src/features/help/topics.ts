import { translate as t } from "../../i18n";
export type HelpTopic = {
  id: string;
  /** Group heading the question is listed under (ADR0528). */
  group: string;
  /** Short label shown beside the question, such as the AI tool it concerns. */
  tag?: string;
  title: string;
  summary: string;
  sections: { title: string; paragraphs: string[] }[];
};

export const helpTopics = (): HelpTopic[] => [{
  id: "codex-closed-window",
  group: t("AI 会话"),
  tag: "Codex",
  title: t("为什么关闭 Codex 窗口后，会话仍在列表中？"),
  summary: t("关闭终端窗口，不一定会结束 Codex 后台保留的会话。"),
  sections: [
    {
      title: t("原因来自 Codex 的后台机制与接口限制"),
      paragraphs: [
        t("Codex 可以让多个终端共用一个后台进程。关闭某个终端窗口，甚至正常退出终端中的 Codex 后，后台仍可能保留该会话，并继续将它报告为活动会话。"),
        t("这一现象源于 Codex 的后台会话保留行为，并非 Vibe Keeper 重新打开或重新启动了已经关闭的终端窗口。"),
      ],
    },
    {
      title: t("为什么 Vibe Keeper 不能直接移除？"),
      paragraphs: [
        t("Vibe Keeper 根据 Codex 提供的活动信息展示会话。目前这些信息无法可靠说明每个会话对应的终端窗口是否仍然打开，因此列表可能继续显示已关闭窗口的会话。"),
        t("仅凭任务完成或长时间没有消息来移除，会误隐藏仍在使用的会话。保留现有启动方式时，需要 Codex 提供更完整的会话与窗口关联信息，才能可靠地自动区分。"),
      ],
    },
    {
      title: t("遇到这种情况，可以怎么做？"),
      paragraphs: [
        t("刷新列表或重启 Vibe Keeper 不保证移除这类会话，因为 Codex 后台可能仍在报告它。"),
        t("如果确定不再使用该会话，可先停用它的定时任务，再关闭列表中的守护开关，避免继续自动发送消息。这些操作不会删除历史，也不会直接隐藏该条目。"),
        t("不要为了清除一个列表项而结束共享的 Codex 后台进程，以免影响其他仍在运行的会话。"),
      ],
    },
  ],
}, {
  id: "claude-remote-stop",
  group: t("AI 会话"),
  tag: "Claude",
  title: t("Claude 远程停止需要系统权限吗？支持哪些终端？"),
  summary: t("在 Vibe Keeper 内置终端中打开的 Claude 无需任何权限即可停止；Windows 支持精确控制台停止；macOS 系统终端停止需要增强窗口控制和系统权限。"),
  sections: [
    {
      title: t("什么情况下需要开启权限？"),
      paragraphs: [
        t("在 Vibe Keeper 内置终端中打开的 Claude 不需要开启任何权限：停止时由内置终端核验当前前台就是该 Claude，再发送一次 Esc。"),
        t("系统终端（macOS Terminal/iTerm2）里的 Claude 请先在电脑端「全局设置 → AI 工具」开启 Claude 下的「增强窗口控制」，再到「隐私与安全性 → 辅助功能」允许实际发起控制请求的应用，并按系统提示允许相关自动化权限。"),
        t("如果从终端启动开发版，系统可能将权限归属于启动它的终端程序；只允许 Vibe Keeper Dev 可能仍不够，请以系统实际提示的应用为准。"),
      ],
    },
    {
      title: t("目前支持哪些运行环境？"),
      paragraphs: [
        t("Vibe Keeper 内置终端（macOS 与 Windows）：Claude 正在回复、调用工具、执行命令或自动重试时均可停止，停止后可在同一会话继续。若在自动重试阶段停止，原消息会放回输入框；正处于审批或选项菜单时，停止等同于取消该菜单。"),
        t("Windows Claude 支持在可核验的独立控制台中停止，包括 API 自动重试期间，无需开启增强窗口控制。停止后原会话保留，可以继续发送消息。"),
        t("macOS 目前适配 Terminal（终端）和 iTerm2 的独立窗口，需要增强窗口控制、辅助功能权限，并保持目标标签页和窗格选中。IDE 集成终端或目标身份不明确时，停止按钮不可用。"),
      ],
    },
  ],
}, {
  // ADR0385: explain that connection and push failures may come from the network environment.
  id: "remote-network-environment",
  group: t("远程连接"),
  tag: t("推送"),
  title: t("手机连不上电脑或收不到推送，可能是什么原因？"),
  summary: t("除了设置问题，很多时候是电脑休眠或所在网络环境限制导致的，换个网络或入口往往就能确认。"),
  sections: [
    {
      title: t("先确认电脑这一侧"),
      paragraphs: [
        t("电脑合盖、睡眠或系统自动休眠后，所有远程入口和推送都会停止；需要长时间离开时请关闭自动休眠。"),
        t("在电脑端“远程连接”点“连接自检”，确认本机服务已连接、所选入口正在监听。手机已配对但提示授权失效时，重新生成配对码配对即可。"),
      ],
    },
    {
      title: t("常见的网络环境原因"),
      paragraphs: [
        t("局域网：公共 Wi-Fi、访客网络常开启设备隔离（AP 隔离），手机与电脑即使连着同一个 Wi-Fi 也互相访问不到；手机开着 VPN 或代理也可能绕开局域网。"),
        t("Tailscale：部分公司、校园网络或限制境外服务的地区会阻断直连或登录，只能走中继时延迟会明显升高，甚至无法连接。"),
        t("自有服务器：服务器防火墙或云厂商安全组未放行端口、SSH 隧道断开都会导致无法访问；在中国大陆的服务器使用域名通常需要 ICP 备案。"),
        t("Cloudflare 中继：workers.dev 在中国大陆通常无法访问，需要绑定托管在同一 Cloudflare 账号的自定义域名；电脑会按系统代理设置连接中继。手机网页需用电脑复制的完整地址（含 # 后面的部分）打开。"),
      ],
    },
    {
      title: t("推送收不到怎么办？"),
      paragraphs: [
        t("每个推送渠道都有“发送测试”，可先确认渠道配置是否正确。电脑休眠或离线时不会发送，恢复后也不会补发。"),
        t("推送需要电脑能访问对应服务；在网络受限的地区，部分境外服务需要电脑配置代理后才能送达。"),
      ],
    },
  ],
}];
