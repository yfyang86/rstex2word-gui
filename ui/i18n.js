// English ↔ Chinese for the app chrome. English is the source language: it
// lives in the markup and in the render code. Chinese is a dictionary of
// exact strings; switching languages walks the DOM and swaps text nodes and
// the common attributes in place, and a MutationObserver translates
// whatever the app renders later — no call site needs to know about it.
//
// Data areas never translate: the source editor, the rendered preview,
// completion lists, KG node labels (add .no-i18n to opt anything else out).
"use strict";
(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.I18N = api;
})(typeof self !== "undefined" ? self : this, function () {

  const ZH = {
    // ── header / account ─────────────────────────────────
    "Change password": "修改密码",
    "Admin console": "管理控制台",
    "Sign out": "退出登录",
    "Keyboard shortcuts (?)": "键盘快捷键 (?)",
    "Keyboard shortcuts": "键盘快捷键",
    "Theme": "主题",
    "Light": "浅色",
    "Dark": "深色",
    "System": "跟随系统",
    "Follow the computer's light / dark setting": "跟随系统的浅色 / 深色设置",
    "About Tex Word Studio": "关于 Tex Word Studio",
    "Account": "账号",
    "Language / 语言": "语言 / Language",

    // ── login ────────────────────────────────────────────
    "Sign in": "登录",
    "Tex Word Studio requires an account.": "Tex Word Studio 需要账号登录。",
    "Username": "用户名",
    "Password": "密码",
    "or": "或",
    "Continue as guest": "以访客身份继续",
    "Guests share one account: everyone signed in as guest sees the same projects.":
      "访客共享同一个账号：所有访客看到相同的工程。",
    "No account? Ask an administrator — there is no sign-up.":
      "没有账号？请联系管理员——本站不开放注册。",

    // ── projects screen ──────────────────────────────────
    "Workspace": "工作区",
    "Documents": "文档",
    "Convert TeX projects into editable Word — preview, polish and export.":
      "将 TeX 工程转换为可编辑的 Word——预览、润色并导出。",
    "Coverage": "覆盖率",
    "Engine metrics": "引擎指标",
    "tex2word conversion metrics across all projects.": "全部工程的 tex2word 转换指标。",
    "Engine report ↗": "引擎报告 ↗",
    "Upload .zip/.tar": "上传 .zip/.tar",
    "Import Markdown": "导入 Markdown",
    "Import arXiv": "导入 arXiv",
    "New project": "新建工程",
    "Project name": "工程名称",
    "Search projects…": "搜索工程…",
    "All": "全部",
    "★ Favourites": "★ 收藏",
    "Archived": "已归档",
    "Back": "返回",
    "Import": "导入",
    "You're using the shared guest account. Everyone signed in as guest sees and can change these projects, and an admin may clear them.":
      "你正在使用共享的访客账号。所有访客都能查看并修改这些工程，管理员可能会清空它们。",

    // ── left panel ───────────────────────────────────────
    "Files": "文件",
    "Show files (Ctrl+B)": "显示文件 (Ctrl+B)",
    "Hide files (Ctrl+B)": "隐藏文件 (Ctrl+B)",
    "Show / hide the file list": "显示 / 隐藏文件列表",
    "Add file": "添加文件",
    "Upload image": "上传图片",
    "Outline": "大纲",
    "Outline of the open file (sections, floats, equations, \\input files)":
      "当前文件的大纲（章节、浮动体、公式、\\input 文件）",
    "File outline": "文件大纲",
    "References": "参考文献",
    "The project's BibTeX references: search, cite, manage":
      "工程的 BibTeX 参考文献：搜索、引用、管理",
    "Filter references…": "筛选参考文献…",
    "Filter references": "筛选参考文献",
    "Add a reference (DOI, arXiv, ISBN, search, paste)":
      "添加参考文献（DOI、arXiv、ISBN、检索、粘贴）",
    "Open the reference manager": "打开参考文献管理器",
    "References — click to cite": "参考文献——点击插入引用",
    "Tools": "工具",
    "Table generator": "表格生成器",
    "Build a LaTeX table visually, or edit the table at the cursor":
      "可视化构建 LaTeX 表格，或编辑光标处的表格",
    "Manage the BibTeX references: add by DOI / arXiv / ISBN, search online, check, clean up":
      "管理 BibTeX 参考文献：按 DOI / arXiv / ISBN 添加、在线检索、检查、清理",
    "TikZ editor": "TikZ 编辑器",
    "Draw a TikZ figure visually, or edit the tikzpicture at the cursor":
      "可视化绘制 TikZ 图形，或编辑光标处的 tikzpicture",
    "LLM KG": "LLM 知识图谱",
    "LLM knowledge graph": "构建 LLM 知识图谱",
    "Knowledge graphs of the document, the BibTeX references and both combined — built with the configured LLM (also /llm-kg in chat)":
      "文档、BibTeX 参考文献及二者结合的知识图谱——由已配置的 LLM 构建（聊天中也可用 /llm-kg）",
    "the knowledge graphs changed": "知识图谱已更新",
    "Drag to resize · double-click to reset": "拖动调整高度 · 双击复位",
    "Drag to resize · double-click to hide": "拖动调整宽度 · 双击隐藏",

    // ── editor pane ──────────────────────────────────────
    "Symbols": "符号",
    "Symbol palette": "符号面板",
    "Import to TeX": "导入为 TeX",
    "Convert this Markdown file to a new .tex file": "将此 Markdown 文件转换为新的 .tex 文件",
    "Save": "保存",
    "Show preview": "显示预览",
    "Hide preview": "隐藏预览",
    "Main file: the document root that is previewed and converted": "主文件：预览和转换所用的文档根",
    "main": "主文件",
    "unsaved changes": "未保存的修改",
    "Click a number to select the line": "点击行号选中该行",
    "file source": "文件源码",

    // ── symbol palette ───────────────────────────────────
    "Search symbols — alpha, arrow, leq…": "搜索符号——alpha、arrow、leq…",
    "Close (Esc)": "关闭 (Esc)",
    "Click to insert · math symbols get": "点击插入 · 数学符号在数学环境外会包上",
    "outside math · Tab completes in the editor": "· 按 Tab 在编辑器中补全",
    "No symbol matches.": "没有匹配的符号。",
    "Recent": "最近",
    "Basic math": "基础运算",
    "Greek": "希腊字母",
    "Letter-like": "字母式符号",
    "Operators": "运算符",
    "Big operators": "大型运算符",
    "Relations": "关系符",
    "Negated": "否定关系",
    "Arrows": "箭头",
    "Sets & logic": "集合与逻辑",
    "Functions": "函数",
    "Geometry": "几何",
    "Scripts & fonts": "花体与字体",
    "Delimiters": "定界符",
    "Accents": "重音符号",
    "Structures": "结构",
    "Spacing": "间距",
    "Text": "文本",

    // ── preview ──────────────────────────────────────────
    "Preview": "预览",
    "stale": "已过期",
    "Word styles": "Word 样式",
    "Show the preview in the Word template's styles (fonts, sizes, spacing, page width)":
      "按 Word 模板的样式显示预览（字体、字号、间距、页宽）",
    "Quick": "快速",
    "Full": "完整",
    "Preview update mode": "预览更新模式",
    "Quick: re-render only the blocks you edit (falls back to a full render when it must)":
      "快速：仅重绘你编辑的块（必要时回退为完整重绘）",
    "Full: re-render the whole document after every edit": "完整：每次编辑后重绘整个文档",
    "Full refresh (re-render everything)": "完整刷新（全部重绘）",

    // ── right panel / convert ────────────────────────────
    "Convert": "转换",
    "Structure": "文档结构",
    "Assistant": "助手",
    "Show panel (Ctrl+Alt+B)": "显示面板 (Ctrl+Alt+B)",
    "Hide panel (Ctrl+Alt+B)": "隐藏面板 (Ctrl+Alt+B)",
    "Word template, conversion settings, convert and report": "Word 模板、转换设置、转换与报告",
    "Word template": "Word 模板",
    "Word templates": "Word 模板库",
    "Style preview": "样式预览",
    "See the template's styles on a sample page": "在示例页面上查看模板样式",
    "Conversion settings": "转换设置",
    "Columns": "分栏",
    "Language": "语言",
    "Citations": "引用",
    "CSL style": "CSL 样式",
    "Number by section": "按章节编号",
    "(1.1, 1.2, …)": "（1.1、1.2……）",
    "Math → image fallback": "数学转图片后备",
    "for formulas Word can't edit": "用于 Word 无法编辑的公式",
    "Save as project defaults": "保存为工程默认设置",
    "Save these as the project's default settings": "将这些保存为工程的默认设置",
    "Convert project": "转换工程",
    "Render pages": "渲染页面",
    "Convert with these settings and show the first pages as Word lays them out (rendered by LibreOffice)":
      "按当前设置转换，并按 Word 的排版显示前几页（由 LibreOffice 渲染）",
    "Convert the project to see the report and download the\u00a0.docx.":
      "转换工程即可查看报告并下载 .docx。",
    "Open the": "打开「",
    "tab to build the document outline.": "」标签页即可构建文档大纲。",

    // ── assistant ────────────────────────────────────────
    "New chat": "新聊天",
    "New session": "新会话",
    "Sessions: switch, search, pin, rename, duplicate, export, delete":
      "会话：切换、搜索、置顶、重命名、复制、导出、删除",
    "Project memory": "工程记忆",
    "Assistant settings: providers, models, skills, prompts": "助手设置：提供商、模型、技能、提示词",
    "Assistant settings": "助手设置",
    "Ask about the paper, or ask for a change… (/ commands, @ files)":
      "询问这篇论文，或要求修改……（/ 命令、@ 文件）",
    "Message the assistant": "向助手发送消息",
    "Model": "模型",
    "Agent": "智能体",
    "Chat": "聊天",
    "Agent: reads the project, runs checks and proposes edits for you to review":
      "智能体：读取工程、运行检查并给出待你审阅的修改建议",
    "Chat: answers from the open file and @-mentioned files, no tools":
      "聊天：仅根据当前文件和 @ 提及的文件回答，不使用工具",
    "Insert a saved prompt": "插入已保存的提示词",
    "Send": "发送",
    "Send (Enter)": "发送 (Enter)",
    "Assistant mode": "助手模式",
    "Providers & models": "提供商与模型",
    "Skills": "技能",
    "Prompts": "提示词",
    "Behaviour": "行为",
    "Only an admin can change these settings; you can view them.":
      "只有管理员可以更改这些设置；你可以查看。",
    "Durable facts the assistant should always know about this document — injected into every chat.":
      "希望助手始终记住的关于本文档的持久事实——会注入每次聊天。",
    "e.g. Uses biblatex; target journal = IEEE; prefer \\citet over \\cite…":
      "例如：使用 biblatex；目标期刊 = IEEE；引用优先用 \\citet 而不是 \\cite…",

    // ── keyboard shortcuts ───────────────────────────────
    "Editor": "编辑器",
    "Save the file": "保存文件",
    "Complete, expand an environment, next placeholder, or indent":
      "补全、展开环境、跳到下一个占位符或缩进",
    "Previous placeholder, or outdent": "上一个占位符，或减少缩进",
    "Show completions": "显示补全列表",
    "Move focus out of the editor": "把焦点移出编辑器",
    "Select that line": "选中该行",
    "Show / hide the files panel": "显示 / 隐藏文件面板",
    "Show / hide the right panel": "显示 / 隐藏右侧面板",
    "Jump to that line of the source": "跳到源码的对应行",
    "Outline item": "大纲条目",
    "Jump to it; an \\input opens its file": "点击跳转；\\input 项会打开其文件",
    "Send a message to the assistant (": "向助手发送消息（",
    "for a new line)": "换行）",
    "In the assistant: pick a skill · mention a file": "在助手中：选择技能 · 提及文件",
    "This list": "本列表",
    "Close a dialog": "关闭对话框",
    "Close": "关闭",

    // ── reference manager ────────────────────────────────
    "Bibliography file": "参考文献文件",
    "Search key, author, title, year, venue…": "搜索键、作者、标题、年份、期刊…",
    "Search references": "搜索参考文献",
    "Show": "显示",
    "Cited": "已引用",
    "Not cited": "未引用",
    "Problems": "有问题",
    "Missing": "缺失",
    "+ New entry": "+ 新条目",
    "Add by ID": "按 ID 添加",
    "DOI, arXiv id, ISBN or a link": "DOI、arXiv 编号、ISBN 或链接",
    "Search online": "在线检索",
    "arXiv, Crossref, DBLP, Semantic Scholar, OpenAlex — and a Google Scholar link":
      "arXiv、Crossref、DBLP、Semantic Scholar、OpenAlex——以及 Google Scholar 链接",
    "Paste BibTeX": "粘贴 BibTeX",
    "Paste BibTeX, e.g. from Google Scholar's Cite → BibTeX":
      "粘贴 BibTeX，例如来自 Google Scholar 的引用 → BibTeX",
    "Clean up…": "清理…",
    "Generate keys…": "生成引用键…",
    "Duplicates": "重复条目",
    "Key pattern, cite command, search sources": "引用键模式、引用命令、检索源",
    "Settings": "设置",
    "Entries": "条目",

    // ── LLM KG ───────────────────────────────────────────
    "Knowledge graph": "知识图谱",
    "Document": "当前文档",
    "Overall": "总览",
    "The sources changed since this graph was built": "图谱构建后来源已发生变化",
    "Delete this graph": "删除此图谱",
    "Full page (and back)": "整页显示（再点恢复）",
    "Full page": "整页显示",
    "Build": "构建",
    "Search nodes…": "搜索节点…",
    "Search nodes": "搜索节点",
    "Layout": "布局",
    "Force layout with cluster clouds": "力导向布局（含分组云）",
    "Force": "力导向",
    "Tree": "树形",
    "Directory-style tree: root → groups → nodes": "目录式树：根 → 分组 → 节点",
    "Mind map": "思维导图",
    "Mind map: one branch per group": "思维导图：每个分组一条分支",
    "Layers": "分层",
    "Stratified: one band per group, fold to collapse": "分层：每个分组一条横带，可折叠",
    "Label, link and node style": "标签、连线和节点样式",
    "Graph style": "图谱样式",
    "Zoom in": "放大",
    "Zoom out": "缩小",
    "Fit the graph": "适配整图",
    "Labels": "标签",
    "Label scale": "标签详略",
    "Short names zoomed out, full names zoomed in": "缩小显示短名，放大显示全名",
    "full": "全名",
    "short": "短名",
    "off": "隐藏",
    "Links": "连线",
    "Link shape": "连线形状",
    "curved": "曲线",
    "straight": "直线",
    "Arrows": "箭头",
    "show link direction": "显示连线方向",
    "Node size": "节点大小",
    "by degree": "按度数",
    "uniform": "统一",
    "Node details": "节点详情",
    "Click a cluster cloud or a legend chip to fold / unfold a group.":
      "点击分组云或图例标签可折叠 / 展开分组。",

    // ── table generator ──────────────────────────────────
    "Table cells": "表格单元格",
    "Result": "结果",
    "updated as you edit the table": "随表格编辑实时更新",
    "Copy": "复制",
    "Insert into editor": "插入编辑器",
    "Load LaTeX table": "加载 LaTeX 表格",
    "Load": "加载",
    "Paste a \\begin{tabular}…\\end{tabular} (or a whole table float)":
      "粘贴 \\begin{tabular}…\\end{tabular}（或整个表格浮动体）",

    // ── TikZ editor ──────────────────────────────────────
    "The TikZ editor is not installed": "尚未安装 TikZ 编辑器",
    "Loading the TikZ editor…": "正在加载 TikZ 编辑器…",
    "Cancel": "取消",

    // ── template preview ─────────────────────────────────
    "View": "视图",
    "Style sheet": "样式页",
    "Rendered page": "页面渲染",

    // ── admin ────────────────────────────────────────────
    "Admin sections": "管理分区",
    "Users": "用户",
    "Projects": "工程",
    "Security": "安全",

    // ── about ────────────────────────────────────────────
    "version …": "版本 …",
    "A web workspace that converts LaTeX to Microsoft Word with the":
      "一个用",
    "engine — preview, round-trip, and an AI assistant.":
      "引擎将 LaTeX 转换为 Microsoft Word 的网页工作区——预览、往返编辑，以及 AI 助手。",
    "App": "应用",
    "Engine": "引擎",
    "License": "许可证",
    "Repository": "代码仓库",

    // ── generic modal ────────────────────────────────────
    "OK": "确定",

    // ── common dynamic strings (rendered by JS) ──────────
    "Saved": "已保存",
    "Saving…": "保存中…",
    "Loading…": "加载中…",
    "Error": "错误",
    "None": "无",
    "Delete": "删除",
    "Rename": "重命名",
    "Duplicate": "创建副本",
    "Export": "导出",
    "Search…": "搜索…",
    "tex": "TeX 工程",
    "markdown": "Markdown",
    "updated": "已更新",
    "1 file": "1 个文件",
  };

  // zh → en for switching back; the round trip must be unambiguous
  const EN = new Map(Object.entries(ZH).map(([en, zh]) => [zh, en]));
  const ATTRS = ["title", "placeholder", "aria-label"];
  const SKIP_TAGS = new Set(["SCRIPT", "STYLE", "TEXTAREA", "CODE", "PRE", "KBD", "SAMP", "SVG", "MATH"]);
  const SKIP_SELS = "#source, #highlight, #preview-doc, #ed-ac, #ed-gutter, #asset-view, .no-i18n";
  const KEY = "tw_lang";

  let lang = "en";
  let observer = null;

  function tr(text) {
    const key = text.trim();
    if (!key) return text;
    const hit = lang === "zh" ? ZH[key] : EN.get(key);
    if (hit === undefined) return text;
    return text.replace(key, hit);  // keep surrounding whitespace
  }

  function translatable(el) {
    if (!el || el.nodeType !== 1) return false;
    if (SKIP_TAGS.has(el.tagName)) return false;
    if (el.matches && el.matches(SKIP_SELS)) return false;
    return true;
  }

  function walk(node) {
    if (node.nodeType === 3) {
      if (translatable(node.parentElement)) {
        const v = tr(node.nodeValue);
        if (v !== node.nodeValue) node.nodeValue = v;
      }
      return;
    }
    if (!translatable(node)) return;
    if (node.hasAttribute) {
      for (const a of ATTRS) {
        if (node.hasAttribute(a)) {
          const v = tr(node.getAttribute(a));
          if (v !== node.getAttribute(a)) node.setAttribute(a, v);
        }
      }
    }
    for (const child of node.childNodes) walk(child);
  }

  function syncButton() {
    const b = document.getElementById("btn-lang");
    if (!b) return;
    b.textContent = lang === "zh" ? "EN" : "中文";
    b.title = lang === "zh" ? "Switch to English" : "切换到中文";
    b.setAttribute("aria-label", b.title);
  }

  function set(next) {
    lang = next;
    try { localStorage.setItem(KEY, lang); } catch { /* private mode */ }
    document.documentElement.lang = lang === "zh" ? "zh-CN" : "en";
    syncButton();
    walk(document.body);
    window.dispatchEvent(new CustomEvent("tw-lang", { detail: { lang } }));
  }

  function init() {
    let saved = null;
    try { saved = localStorage.getItem(KEY); } catch { /* private mode */ }
    lang = saved === "zh" || saved === "en"
      ? saved
      : ((navigator.language || "en").toLowerCase().startsWith("zh") ? "zh" : "en");
    document.documentElement.lang = lang === "zh" ? "zh-CN" : "en";
    syncButton();
    observer = new MutationObserver((muts) => {
      if (lang === "en") return;  // English is the render language already
      for (const m of muts) {
        if (m.type === "childList") m.addedNodes.forEach(walk);
        else if (m.type === "characterData") walk(m.target);
        else if (m.type === "attributes" && m.target.nodeType === 1) {
          const el = m.target;
          if (translatable(el) && el.hasAttribute(m.attributeName)) {
            const cur = el.getAttribute(m.attributeName);
            const v = tr(cur);
            if (v !== cur) el.setAttribute(m.attributeName, v);  // a no-op set still fires a record
          }
        }
      }
    });
    observer.observe(document.documentElement,
      { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ATTRS });
    const b = document.getElementById("btn-lang");
    if (b) b.addEventListener("click", () => set(lang === "zh" ? "en" : "zh"));
    if (lang === "zh") walk(document.body);
  }

  if (typeof document !== "undefined" && typeof window !== "undefined") {
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
    else init();
  }

  return { t: tr, lang: () => lang, set, walk, ZH, EN };
});
