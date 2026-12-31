import { JSC_PREBUILT, MODULE_NEEDS } from '~/lib/repo.mjs';
import type { Lang } from '~/lib/url';

// Text of the landing page. A “|” in a heading is a place where Chinese may break the line; `code` is code.
const count = MODULE_NEEDS.size;
const x64 = JSC_PREBUILT.filter((t) => /linux|windows/.test(t)).every((t) => t.startsWith('x86_64')) ? ' (x86-64)' : '';

const en = {
  title: 'Rong: run JavaScript inside your Rust program',
  description: 'A Rust library with one API over QuickJS, JavaScriptCore and HarmonyOS’s JSVM. Call Rust from scripts, set deadlines, and choose what scripts may use.',
  nav: { skip: 'Skip to content', home: 'Rong home', main: 'Main', engines: 'Engines', rust: 'Rust in scripts', limits: 'Deadlines', modules: 'Modules', docs: 'Docs', menu: 'Menu', toDark: 'Use the dark theme', toLight: 'Use the light theme', other: '中文', github: 'Rong on GitHub' },
  hero: {
    h1: 'Run JavaScript inside your Rust program.',
    lede: 'Rong is a library that gives a Rust program a JavaScript runtime. Scripts use your Rust types and await your async functions. Underneath runs QuickJS, JavaScriptCore or HarmonyOS’s JSVM: choose for each platform, and keep the same code.',
    start: 'Get started', github: 'See the source', copy: 'Copy', copied: 'Copied',
    release: 'What is new in {v}', rust: 'Rust', rustAfter: 'or later', license: 'MIT or Apache-2.0',
    inRust: 'A Rust type, with an async method', inJs: 'A script awaits two calls at once', back: 'Rust awaits the script',
    figure: 'A Rust type with an async method, a script that awaits two calls of it, and the text that Rust gets back',
  },
  engines: {
    h2: 'One API. An engine for every platform.',
    lede: 'You name the engine in `Cargo.toml`. The Rust code you write stays the same.',
    caption: 'Which engine runs on which platform',
    engine: 'Engine',
    everywhere: 'Compiled into your program', system: 'Part of the system', prebuilt: `Downloaded by the build${x64}`, own: 'From your own build', jsvm: 'Part of the system', none: 'Not available',
    list: [
      { name: 'QuickJS', feature: 'quickjs', text: 'Small, and the same on every platform. You can add a JIT compiler to it, except on iOS.' },
      { name: 'JavaScriptCore', feature: 'jscore', text: 'WebKit’s engine. macOS and iOS already have it, so an app for them carries no engine of its own.' },
      { name: 'JSVM', feature: 'jsvm', text: 'The V8 that HarmonyOS offers to native code.' },
    ],
    both: 'One program can also run two engines side by side.', more: 'Choose an engine',
  },
  rust: {
    h2: 'Your Rust functions become JavaScript functions.',
    lede: 'Arguments and results are converted for you. A script that passes the wrong type gets an error that says what was expected.',
    cap1: 'In Rust', cap2: 'In a script',
    rowsLabel: 'What scripts see', from: 'Rust', becomes: 'JavaScript',
    rows: [
      ['async fn', 'a promise'],
      ['Err(error)', 'a thrown error, with a `code`'],
      ['Option<T>', 'the value, or `null`'],
      ['Vec<T>', 'an array'],
      ['#[js_class] struct', 'a class, made with `new`'],
      ['JSFunc', 'a callback you can call'],
    ],
    more: 'Call Rust from JavaScript', types: 'See every type',
  },
  limits: {
    h2: 'A script that never ends does not hang your program.',
    lede: 'Give a call a deadline. When it passes, you get a timeout error, the script is stopped, and its thread takes the next task.',
    question: 'Can it stop a loop that never pauses?',
    rows: [
      ['QuickJS', 'Yes', ''],
      ['JavaScriptCore from the build', 'Yes', ''],
      ['JavaScriptCore of macOS and iOS', 'If you ask for it', 'The `jscore-interrupt` feature uses a private Apple API, which matters for the App Store.'],
      ['JSVM', 'No', 'You still get the timeout error. The thread is busy until the script pauses.'],
    ],
    more: 'Set a deadline',
  },
  workers: {
    h2: 'Spread scripts over threads.',
    lede: 'A pool holds several runtimes, each on a thread of its own. You choose how work reaches them.',
    worker: 'Thread',
    shared: { title: 'Whichever is free', text: 'For scripts that keep nothing between calls.', alt: 'Shared pool: tasks for anna, ben and cara run on whichever of three threads is free.' },
    pinned: { title: 'Always the same one for a key', text: 'For a user, a document or a session that keeps state.', alt: 'Pinned pool: every task for anna runs on thread 1, every task for ben on thread 2, every task for cara on thread 3.' },
    more: 'Run scripts on several threads',
  },
  modules: {
    h2: 'Scripts can use what you give them.',
    lede: `A new context has the JavaScript language, but no files and no network. ${count} modules add such things, and you install the ones you want.`,
    more: 'See every module',
  },
  cli: {
    h2: 'Try it before you write any Rust.',
    lede: 'The `rong` command runs a script with every module installed. Start it without a file and you can type JavaScript line by line.',
    more: 'Write and run scripts',
  },
  foot: {
    meaning: '融, róng: to melt, to merge.', text: 'JavaScript and Rust, made into one program.',
    docs: 'Docs', project: 'Project', packages: 'Packages',
    links: { start: 'Get started', modules: 'Modules', testing: 'Test JavaScript', source: 'Source', changelog: 'Changelog', contribute: 'Contribute', skills: 'Skills for coding agents', types: 'TypeScript types', crate: 'rong', api: 'Rust API' },
  },
};

const zh: typeof en = {
  title: 'Rong：在 Rust 程序里运行 JavaScript',
  description: '一个 Rust 库，用同一套 API 支持 QuickJS、JavaScriptCore 和鸿蒙的 JSVM。脚本可以调用 Rust 函数，运行时间可以限制，能用哪些功能由你决定。',
  nav: { skip: '跳到正文', home: 'Rong 首页', main: '主导航', engines: '引擎', rust: '脚本调用 Rust', limits: '超时', modules: '模块', docs: '文档', menu: '菜单', toDark: '换成深色', toLight: '换成浅色', other: 'EN', github: 'GitHub 上的 Rong' },
  hero: {
    h1: '在 Rust 程序里|运行 JavaScript',
    lede: 'Rong 是一个 Rust 库，让你的程序能运行 JavaScript。你用 Rust 写的类型和 async 函数，脚本都可以直接用。引擎有 QuickJS、JavaScriptCore 和鸿蒙的 JSVM，每个平台可以选不同的，代码不用改。',
    start: '开始使用', github: '查看源码', copy: '复制', copied: '已复制',
    release: '{v} 更新了什么', rust: 'Rust', rustAfter: '或更新版本', license: 'MIT 或 Apache-2.0 许可',
    inRust: '用 Rust 写一个类型，方法可以是 async', inJs: '在脚本里 await，同时读两个文件', back: '回到 Rust，同样用 .await 拿结果',
    figure: '一个带 async 方法的 Rust 类型、同时等待两次调用的脚本，以及 Rust 收到的文字',
  },
  engines: {
    h2: '一套 API，|支持三个引擎',
    lede: '在 `Cargo.toml` 里选引擎，Rust 代码不用改。',
    caption: '各平台上可用的引擎',
    engine: '引擎',
    everywhere: '编译进你的程序', system: '系统自带', prebuilt: `构建时自动下载${x64.replace(' (', '（').replace(')', '）')}`, own: '需要自己构建', jsvm: '系统自带', none: '不可用',
    list: [
      { name: 'QuickJS', feature: 'quickjs', text: '体积小，各个平台上行为一致。除 iOS 外，还可以开启 JIT。' },
      { name: 'JavaScriptCore', feature: 'jscore', text: 'WebKit 的引擎。macOS 和 iOS 系统自带，应用里不用再打包一个。' },
      { name: 'JSVM', feature: 'jsvm', text: '鸿蒙提供给原生代码的 V8。' },
    ],
    both: '同一个程序也可以同时运行两个引擎。', more: '选择引擎',
  },
  rust: {
    h2: '脚本可以直接|调用 Rust 函数',
    lede: '参数和返回值会自动转换。脚本传错了类型，会收到一个错误，里面写明应该传什么。',
    cap1: 'Rust 里', cap2: '脚本里',
    rowsLabel: '脚本看到的样子', from: 'Rust', becomes: 'JavaScript',
    rows: [
      ['async fn', '一个 Promise'],
      ['Err(error)', '抛出的错误，带 `code`'],
      ['Option<T>', '值，或者 `null`'],
      ['Vec<T>', '数组'],
      ['#[js_class] struct', '一个类，用 `new` 创建'],
      ['JSFunc', '回调函数'],
    ],
    more: '从 JavaScript 调用 Rust', types: '查看类型对照表',
  },
  limits: {
    h2: '脚本陷入死循环，|程序也不会卡住',
    lede: '给调用设一个时限。超时后你会收到错误，脚本会被停掉，线程接着处理下一个任务。',
    question: '遇到死循环，能停下来吗？',
    rows: [
      ['QuickJS', '能', ''],
      ['构建时下载的 JavaScriptCore', '能', ''],
      ['macOS 和 iOS 自带的 JavaScriptCore', '要手动开启', '`jscore-interrupt` 用到了 Apple 的私有 API，要上架 App Store 的话请留意。'],
      ['JSVM', '不能', '你还是会按时收到超时错误，但线程要等脚本停顿时才能空出来。'],
    ],
    more: '设置时限',
  },
  workers: {
    h2: '用多个线程运行脚本',
    lede: '一个池里有多个运行时，每个占一个线程。任务怎么分配，有两种方式。',
    worker: '线程',
    shared: { title: '谁空闲就交给谁', text: '适合每次调用互不相关的脚本。', alt: '共享池：anna、ben 和 cara 的任务在三个线程里哪个空闲就用哪个。' },
    pinned: { title: '同一个键固定用同一个线程', text: '适合需要保留状态的场景，比如每个用户、文档或会话一个键。', alt: '固定池：anna 的任务都在线程 1，ben 的都在线程 2，cara 的都在线程 3。' },
    more: '在多个线程上运行脚本',
  },
  modules: {
    h2: '脚本能用什么，|由你决定',
    lede: `刚创建的上下文里只有 JavaScript 语言本身，不能读文件，也不能联网。这些功能由 ${count} 个模块提供，要用哪个就装哪个。`,
    more: '查看全部模块',
  },
  cli: {
    h2: '不写 Rust，|也可以先试试',
    lede: '`rong` 命令自带全部模块，可以直接运行脚本。不带文件名启动，就能一行一行地输入 JavaScript。',
    more: '编写和运行脚本',
  },
  foot: {
    meaning: '融：融化，融合。', text: '把 JavaScript 和 Rust 融成一个程序。',
    docs: '文档', project: '项目', packages: '软件包',
    links: { start: '开始使用', modules: '模块', testing: '测试 JavaScript', source: '源码', changelog: '更新日志', contribute: '参与贡献', skills: '给 AI 编程助手的 Skill', types: 'TypeScript 类型', crate: 'rong', api: 'Rust API' },
  },
};

export const HOME: Record<Lang, typeof en> = { en, zh };
export type Home = typeof en;

const escape = (s: string) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
/** `code` as code, and “|” as a place to break. */
export const rich = (s: string) => escape(s).replace(/`([^`]+)`/g, '<code translate="no">$1</code>').replace(/\|/g, '<wbr>');
