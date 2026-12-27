export type SupportedLanguage =
	| "en"
	| "es"
	| "zh"
	| "hi"
	| "ar"
	| "fr"
	| "pt"
	| "bn"
	| "ru"
	| "ur";

export interface LanguageOption {
	code: SupportedLanguage;
	name: string;
	native: string;
	dir?: "ltr" | "rtl";
}

export const LANGUAGE_OPTIONS: LanguageOption[] = [
	{ code: "en", name: "English", native: "English", dir: "ltr" },
	{ code: "es", name: "Spanish", native: "Español", dir: "ltr" },
	{ code: "zh", name: "Chinese", native: "中文", dir: "ltr" },
	{ code: "hi", name: "Hindi", native: "हिन्दी", dir: "ltr" },
	{ code: "ar", name: "Arabic", native: "العربية", dir: "rtl" },
	{ code: "fr", name: "French", native: "Français", dir: "ltr" },
	{ code: "pt", name: "Portuguese", native: "Português", dir: "ltr" },
	{ code: "bn", name: "Bengali", native: "বাংলা", dir: "ltr" },
	{ code: "ru", name: "Russian", native: "Русский", dir: "ltr" },
	{ code: "ur", name: "Urdu", native: "اردو", dir: "rtl" },
];

export const TRANSLATIONS: Record<SupportedLanguage, Record<string, string>> = {
	en: {
		"nav.brandSubtitle": "Memory core",
		"nav.docs": "Documentation",
		"nav.roadmap": "Roadmap",
		"nav.features": "Features & Maturity",
		"nav.tools": "Tools & Protocols",
		"nav.login": "Xavier Cloud",
		"nav.internalEn": "EN",
		"nav.internalEs": "ES",

		"hero.badge": "LOCAL-FIRST · WRITTEN IN RUST",
		"hero.title": "Memory for AI agents",
		"hero.titleGradient": "that runs on your own machine",
		"hero.description":
			"Xavier stores what your agents learn in SQLite on your computer and finds it again by meaning, keyword or code symbol. It works without an account, over HTTP, CLI and MCP.",
		"hero.ctaCloud": "Xavier Cloud (optional)",
		"hero.factStorage": "On your computer",
		"hero.factStorageLabel": "Data in SQLite",
		"hero.factInterfaces": "HTTP · CLI · MCP",
		"hero.factInterfacesLabel": "Interfaces",
		"hero.factLicense": "AGPL-3.0",
		"hero.factLicenseLabel": "Open source, or commercial",
		"hero.factAccount": "No account",
		"hero.factAccountLabel": "The cloud is optional",
		"hero.ctaDaemon": "Download for Windows, Linux or macOS (Apple Silicon)",

		"pipeline.tag": "HOW IT WORKS",
		"pipeline.title": "From loose notes to context your agents can use",
		"pipeline.subtitle":
			"Four steps. The last two are optional; training is experimental.",
		"pipeline.p1Title": "Store",
		"pipeline.p1Desc":
			"Memories, decisions and code symbols are indexed in a local database.",
		"pipeline.p2Title": "Review",
		"pipeline.p2Desc":
			"Root causes and architecture decisions are recorded so an agent can question them later.",
		"pipeline.p3Title": "Anonymize (optional)",
		"pipeline.p3Desc":
			"Before an export, Xavier looks for personal data, keys and paths and replaces them. Review the result before sharing it.",
		"pipeline.p4Title": "Train small models (experimental)",
		"pipeline.p4Desc":
			"Use your own data to train small specialized models that run locally.",

		"roadmap.tag": "ROADMAP",
		"roadmap.title": "What is published",
		"roadmap.subtitle": "The current version is 1.4.1.",
		"roadmap.m1Title": "Foundation",
		"roadmap.m1Desc":
			"First storage engine in Rust, vector search and local SQLite persistence.",
		"roadmap.m1Status": "Completed",
		"roadmap.m2Title": "Code graph and MCP",
		"roadmap.m2Desc":
			"Code symbol navigation, hybrid search and tools for coding agents.",
		"roadmap.m2Status": "Completed",
		"roadmap.m3Title": "Supported core",
		"roadmap.m3Desc":
			"Installers, a stable core separated from experimental modules, and optional encrypted backup.",
		"roadmap.m3Status": "Current version",

		"features.tag": "FEATURES",
		"features.title": "What is stable and what is experimental",
		"features.subtitle":
			"Stable features are enabled by default. Experimental ones have to be enabled at build time.",
		"features.tierCore": "V1 Supported Core (Default)",
		"features.tierCoreDesc": "Capabilities enabled by default in Cargo.toml.",
		"features.tierExp": "Experimental Opt-In (Feature Flags)",
		"features.tierExpDesc":
			"Advanced research features isolated under compile-time flags.",
		"features.maturity": "Maturity",

		"tools.tag": "TOOLS",
		"tools.title": "Three ways to use it",
		"tools.subtitle":
			"Connect Xavier through the Model Context Protocol (MCP), the command line or the REST API.",
		"tools.tabMcp": "MCP tools",
		"tools.tabCli": "CLI Commands",
		"tools.tabRest": "REST API (:8006)",
		"tools.mcpDesc":
			"Tools for Claude Code, Cursor, Hermes and other agents, over Stdio and HTTP/SSE.",
		"tools.cliDesc":
			"Terminal commands. `xavier exec` shortens long outputs so the agent reads less.",
		"tools.restDesc": "Local REST API on port 8006.",

		"privacy.tag": "PRIVACY",
		"privacy.title":
			"Your data stays on your machine unless you decide otherwise",
		"privacy.desc":
			"Xavier stores memory locally. Data leaves your computer when you turn on something that sends it: an external model or embedding provider, the cloud backup, a connection to other nodes, or an export.",
		"privacy.p4Btn": "P4: Local Only",
		"privacy.p3Btn": "P3: Anonymized export",
		"privacy.p4Title": "P4: local only",
		"privacy.p4Desc":
			"With local models and embeddings, processing happens on your computer.",
		"privacy.p3Title": "P3: anonymized dataset",
		"privacy.p3Desc":
			"Replaces variables, credentials and personal data before exporting. No automatic filter is perfect: check the dataset before you upload it.",

		"experts.catalogTitle": "Synthesizable Micro-Experts Catalog",

		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
		"footer.badge": "Local-first",

		"onboarding.title": "Local Quickstart",
		"onboarding.stepProgress": "Step {step} of {total} · {subtitle}",
		"onboarding.skipSetup": "Skip setup",
		"onboarding.skipForNow": "Skip for now",
		"onboarding.back": "Back",
		"onboarding.continue": "Continue",
		"onboarding.finish": "Finish",
		"onboarding.saving": "Saving...",
		"onboarding.hardware.subtitle": "Choose how Xavier runs local models",
		"onboarding.hardware.gpuTitle": "GPU Acceleration",
		"onboarding.hardware.gpuDetected":
			"Recommended for fast local inference. WebGL GPU detected.",
		"onboarding.hardware.gpuNotDetected":
			"Recommended for fast local inference. No supported GPU detected.",
		"onboarding.hardware.cpuTitle": "CPU Fallback",
		"onboarding.hardware.cpuDesc":
			"Runs on system RAM ({ram} GB detected). Best for low-power mode.",
		"onboarding.hardware.cpuDescUnknownRam":
			"Runs on system RAM. Best for low-power mode.",
		"onboarding.hardware.settingsNote":
			"You can change hardware settings anytime in Settings.",
		"onboarding.hardware.checking": "Checking local node hardware...",
		"onboarding.telegram.subtitle": "Connect Telegram notifications (optional)",
		"onboarding.telegram.label": "Telegram Bot Token",
		"onboarding.telegram.placeholder": "123456789:ABCdefGHIjklMNOpqrsTUVwxyz",
		"onboarding.telegram.helper":
			"Optional. Leave blank to skip. Required to receive notifications and interact via Telegram.",
		"onboarding.securityBanner.message":
			"Protect your local node with two-factor authentication",
		"onboarding.securityBanner.setupCta": "Set up 2FA",
		"onboarding.securityBanner.dismiss": "Dismiss banner",
		"onboarding.securityBanner.daemonLabel": "Daemon: {status}",
		"onboarding.securityBanner.statusOnline": "Online",
		"onboarding.securityBanner.statusOffline": "Offline",
		"onboarding.securityBanner.statusChecking": "Checking",
		"onboarding.securityBanner.statusDegraded": "Degraded",
	},

	es: {
		"nav.brandSubtitle": "Memoria",
		"nav.docs": "Documentación",
		"nav.roadmap": "Hoja de Ruta",
		"nav.features": "Funciones",
		"nav.tools": "Herramientas",
		"nav.login": "Xavier Cloud",
		"nav.internalEn": "EN",
		"nav.internalEs": "ES",

		"hero.badge": "LOCAL-FIRST · ESCRITO EN RUST",
		"hero.title": "Memoria para agentes de IA",
		"hero.titleGradient": "que ejecutas en tu propia máquina",
		"hero.description":
			"Xavier guarda lo que aprenden tus agentes en una base SQLite en tu equipo y lo encuentra por significado, por palabra o por símbolo de código. Funciona sin cuenta, por HTTP, CLI y MCP.",
		"hero.ctaCloud": "Xavier Cloud (opcional)",
		"hero.factStorage": "En tu equipo",
		"hero.factStorageLabel": "Datos en SQLite",
		"hero.factInterfaces": "HTTP · CLI · MCP",
		"hero.factInterfacesLabel": "Interfaces",
		"hero.factLicense": "AGPL-3.0",
		"hero.factLicenseLabel": "Código abierto, o comercial",
		"hero.factAccount": "Sin cuenta",
		"hero.factAccountLabel": "La nube es opcional",
		"hero.ctaDaemon": "Descargar para Windows, Linux o macOS (Apple Silicon)",

		"pipeline.tag": "CÓMO FUNCIONA",
		"pipeline.title": "De notas sueltas a contexto que tus agentes pueden usar",
		"pipeline.subtitle":
			"Cuatro pasos. Los dos últimos son opcionales; el entrenamiento es experimental.",
		"pipeline.p1Title": "Guardar",
		"pipeline.p1Desc":
			"Las memorias, las decisiones y los símbolos de código se indexan en una base local.",
		"pipeline.p2Title": "Revisar",
		"pipeline.p2Desc":
			"Se registran causas y decisiones de arquitectura para que un agente pueda cuestionarlas después.",
		"pipeline.p3Title": "Anonimizar (opcional)",
		"pipeline.p3Desc":
			"Antes de exportar, Xavier busca datos personales, claves y rutas y los reemplaza. Revisa el resultado antes de compartirlo.",
		"pipeline.p4Title": "Entrenar modelos pequeños (experimental)",
		"pipeline.p4Desc":
			"Usa tus propios datos para entrenar modelos pequeños y especializados que corren en local.",

		"roadmap.tag": "HOJA DE RUTA",
		"roadmap.title": "Qué está publicado",
		"roadmap.subtitle": "La versión actual es la 1.4.1.",
		"roadmap.m1Title": "Fundación",
		"roadmap.m1Desc":
			"Primer motor de almacenamiento en Rust, búsqueda vectorial y persistencia local en SQLite.",
		"roadmap.m1Status": "Completado",
		"roadmap.m2Title": "Grafo de código y MCP",
		"roadmap.m2Desc":
			"Navegación por símbolos de código, búsqueda híbrida y herramientas para agentes de programación.",
		"roadmap.m2Status": "Completado",
		"roadmap.m3Title": "Núcleo soportado",
		"roadmap.m3Desc":
			"Instaladores, núcleo estable separado de los módulos experimentales y copia cifrada opcional.",
		"roadmap.m3Status": "Versión actual",

		"features.tag": "FUNCIONES",
		"features.title": "Qué es estable y qué es experimental",
		"features.subtitle":
			"Las funciones estables vienen activadas. Las experimentales hay que activarlas al compilar.",
		"features.tierCore": "V1 Core Soportado (Por Defecto)",
		"features.tierCoreDesc": "Capacidades activadas de fábrica en Cargo.toml.",
		"features.tierExp": "Experimental Opt-In (Feature Flags)",
		"features.tierExpDesc":
			"Módulos avanzados de investigación aislados bajo flags de compilación.",
		"features.maturity": "Madurez",

		"tools.tag": "HERRAMIENTAS",
		"tools.title": "Tres formas de usarlo",
		"tools.subtitle":
			"Conecta Xavier por Model Context Protocol (MCP), por línea de comandos o por la API REST.",
		"tools.tabMcp": "Herramientas MCP",
		"tools.tabCli": "Comandos CLI",
		"tools.tabRest": "API REST (:8006)",
		"tools.mcpDesc":
			"Herramientas para Claude Code, Cursor, Hermes y otros agentes, por Stdio y HTTP/SSE.",
		"tools.cliDesc":
			"Comandos de terminal. `xavier exec` acorta las salidas largas para que el agente lea menos.",
		"tools.restDesc": "API REST local en el puerto 8006.",

		"privacy.tag": "PRIVACIDAD",
		"privacy.title":
			"Tus datos se quedan en tu máquina salvo que decidas otra cosa",
		"privacy.desc":
			"Xavier guarda la memoria en local. Los datos salen de tu equipo cuando activas algo que los envía: un proveedor externo de modelos o embeddings, la copia en la nube, la conexión con otros nodos o una exportación.",
		"privacy.p4Btn": "P4: Solo Local",
		"privacy.p3Btn": "P3: Exportación anonimizada",
		"privacy.p4Title": "P4: solo local",
		"privacy.p4Desc":
			"Con modelos y embeddings locales, el procesamiento ocurre en tu equipo.",
		"privacy.p3Title": "P3: conjunto de datos anonimizado",
		"privacy.p3Desc":
			"Reemplaza variables, credenciales y datos personales antes de exportar. Ningún filtro automático es perfecto: revisa el conjunto antes de subirlo.",

		"experts.catalogTitle": "Catálogo de Micro-Expertos Sintetizables",

		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
		"footer.badge": "Local-first",

		"onboarding.title": "Inicio Rápido Local",
		"onboarding.stepProgress": "Paso {step} de {total} · {subtitle}",
		"onboarding.skipSetup": "Omitir configuración",
		"onboarding.skipForNow": "Omitir por ahora",
		"onboarding.back": "Atrás",
		"onboarding.continue": "Continuar",
		"onboarding.finish": "Finalizar",
		"onboarding.saving": "Guardando...",
		"onboarding.hardware.subtitle":
			"Elige cómo ejecuta Xavier los modelos locales",
		"onboarding.hardware.gpuTitle": "Aceleración GPU",
		"onboarding.hardware.gpuDetected":
			"Recomendado para inferencia local rápida. GPU WebGL detectada.",
		"onboarding.hardware.gpuNotDetected":
			"Recomendado para inferencia local rápida. No se detectó una GPU compatible.",
		"onboarding.hardware.cpuTitle": "Respaldo CPU",
		"onboarding.hardware.cpuDesc":
			"Se ejecuta en la RAM del sistema ({ram} GB detectados). Ideal para bajo consumo.",
		"onboarding.hardware.cpuDescUnknownRam":
			"Se ejecuta en la RAM del sistema. Ideal para bajo consumo.",
		"onboarding.hardware.settingsNote":
			"Puedes cambiar los ajustes de hardware en cualquier momento en Configuración.",
		"onboarding.hardware.checking": "Comprobando hardware del nodo local...",
		"onboarding.telegram.subtitle":
			"Conectar notificaciones de Telegram (opcional)",
		"onboarding.telegram.label": "Token de Bot de Telegram",
		"onboarding.telegram.placeholder": "123456789:ABCdefGHIjklMNOpqrsTUVwxyz",
		"onboarding.telegram.helper":
			"Opcional. Déjalo vacío para omitir. Necesario para recibir notificaciones e interactuar vía Telegram.",
		"onboarding.securityBanner.message":
			"Protege tu nodo local con autenticación en dos pasos",
		"onboarding.securityBanner.setupCta": "Configurar 2FA",
		"onboarding.securityBanner.dismiss": "Descartar aviso",
		"onboarding.securityBanner.daemonLabel": "Daemon: {status}",
		"onboarding.securityBanner.statusOnline": "En línea",
		"onboarding.securityBanner.statusOffline": "Sin conexión",
		"onboarding.securityBanner.statusChecking": "Comprobando",
		"onboarding.securityBanner.statusDegraded": "Degradado",
	},

	zh: {
		"nav.brandSubtitle": "认知核心",
		"nav.docs": "文档",
		"nav.roadmap": "路线图",
		"nav.features": "特性与成熟度",
		"nav.tools": "工具与协议",
		"nav.login": "Xavier Cloud",
		"hero.badge": "本地优先 · 使用 RUST 编写",
		"hero.title": "AI 智能体的记忆",
		"hero.titleGradient": "在你自己的电脑上运行",
		"hero.description":
			"Xavier 将智能体学到的内容保存在你电脑上的 SQLite 中，并可按含义、关键词或代码符号检索。",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "下载 (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "项目路线图",
		"roadmap.title": "已发布内容",
		"features.tag": "特性成熟度矩阵",
		"features.title": "稳定功能与实验功能",
		"tools.tag": "工具套件与运行机制",
		"tools.title": "三种使用方式",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	hi: {
		"nav.brandSubtitle": "संज्ञानात्मक कोर",
		"nav.docs": "दस्तावेज़",
		"nav.roadmap": "रोडमैप",
		"nav.features": "विशेषताएं एवं परिपक्वता",
		"nav.tools": "उपकरण और प्रोटोकॉल",
		"nav.login": "Xavier Cloud",
		"hero.badge": "लोकल-फ़र्स्ट · RUST में लिखा गया",
		"hero.title": "AI एजेंट्स के लिए मेमोरी",
		"hero.titleGradient": "जो आपके अपने कंप्यूटर पर चलती है",
		"hero.description":
			"Xavier आपके एजेंट्स की सीखी बातें आपके कंप्यूटर पर SQLite में रखता है और उन्हें अर्थ, शब्द या कोड सिंबल से खोजता है।",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "डाउनलोड करें (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "परियोजना रोडमैप",
		"roadmap.title": "क्या प्रकाशित है",
		"features.tag": "फीचर परिपक्वता मैट्रिक्स",
		"features.title": "क्या स्थिर है और क्या प्रायोगिक",
		"tools.tag": "टूल सूट और संचालन",
		"tools.title": "इसे इस्तेमाल करने के तीन तरीके",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	ar: {
		"nav.brandSubtitle": "النواة المعرفية",
		"nav.docs": "التوثيق",
		"nav.roadmap": "خارطة الطريق",
		"nav.features": "الميزات والنضج",
		"nav.tools": "الأدوات والبروتوكولات",
		"nav.login": "Xavier Cloud",
		"hero.badge": "محلي أولاً · مكتوب بلغة RUST",
		"hero.title": "ذاكرة لوكلاء الذكاء الاصطناعي",
		"hero.titleGradient": "تعمل على جهازك الخاص",
		"hero.description":
			"يحفظ Xavier ما يتعلمه وكلاؤك في قاعدة SQLite على جهازك، ويعثر عليه بالمعنى أو بالكلمة أو برمز الكود.",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "تنزيل (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "خارطة طريق المشروع",
		"roadmap.title": "ما نُشر",
		"features.tag": "مصفوفة نضج الميزات",
		"features.title": "ما هو مستقر وما هو تجريبي",
		"tools.tag": "حزمة الأدوات وآلية العمل",
		"tools.title": "ثلاث طرق لاستخدامه",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	fr: {
		"nav.brandSubtitle": "Cœur Cognitif",
		"nav.docs": "Documentation",
		"nav.roadmap": "Feuille de Route",
		"nav.features": "Fonctionnalités & Maturité",
		"nav.tools": "Outils & Protocoles",
		"nav.login": "Xavier Cloud",
		"hero.badge": "LOCAL-FIRST · ÉCRIT EN RUST",
		"hero.title": "La mémoire des agents IA",
		"hero.titleGradient": "qui tourne sur votre propre machine",
		"hero.description":
			"Xavier enregistre ce que vos agents apprennent dans SQLite sur votre ordinateur et le retrouve par le sens, par mot-clé ou par symbole de code.",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "Télécharger (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "FEUILLE DE ROUTE CANONIQUE",
		"roadmap.title": "Ce qui est publié",
		"features.tag": "MATRICE DE MATURITÉ DES FEATURES",
		"features.title": "Ce qui est stable et ce qui est expérimental",
		"tools.tag": "SUITE D'OUTILS & FONCTIONNEMENT",
		"tools.title": "Trois façons de l'utiliser",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	pt: {
		"nav.brandSubtitle": "Núcleo Cognitivo",
		"nav.docs": "Documentação",
		"nav.roadmap": "Roteiro",
		"nav.features": "Funcionalidades & Maturidade",
		"nav.tools": "Ferramentas & Protocolos",
		"nav.login": "Xavier Cloud",
		"hero.badge": "LOCAL-FIRST · ESCRITO EM RUST",
		"hero.title": "Memória para agentes de IA",
		"hero.titleGradient": "que roda na sua própria máquina",
		"hero.description":
			"O Xavier guarda o que seus agentes aprendem em SQLite no seu computador e encontra por significado, palavra ou símbolo de código.",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "Baixar (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "ROTEIRO CANÔNICO DO PROJETO",
		"roadmap.title": "O que está publicado",
		"features.tag": "MATRIZ DE MATURIDADE DE RECURSOS",
		"features.title": "O que é estável e o que é experimental",
		"tools.tag": "SUÍTE DE FERRAMENTAS & OPERAÇÃO",
		"tools.title": "Três formas de usar",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	bn: {
		"nav.brandSubtitle": "জ্ঞানীয় কোর",
		"nav.docs": "ডকুমেন্টেশন",
		"nav.roadmap": "রোডম্যাপ",
		"nav.features": "বৈশিষ্ট্য ও পরিপক্কতা",
		"nav.tools": "টুলস ও প্রোটোকল",
		"nav.login": "Xavier Cloud",
		"hero.badge": "লোকাল-ফার্স্ট · RUST-এ লেখা",
		"hero.title": "এআই এজেন্টদের জন্য মেমরি",
		"hero.titleGradient": "যা আপনার নিজের কম্পিউটারে চলে",
		"hero.description":
			"আপনার এজেন্টরা যা শেখে Xavier তা আপনার কম্পিউটারের SQLite-এ রাখে এবং অর্থ, শব্দ বা কোড সিম্বল দিয়ে খুঁজে দেয়।",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "ডাউনলোড করুন (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "প্রজেক্ট রোডম্যাপ",
		"roadmap.title": "কী প্রকাশিত",
		"features.tag": "ফিচার পরিপক্কতা ম্যাট্রিক্স",
		"features.title": "কোনটি স্থিতিশীল, কোনটি পরীক্ষামূলক",
		"tools.tag": "টুল স্যুট ও কার্যপ্রণালী",
		"tools.title": "ব্যবহারের তিনটি উপায়",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	ru: {
		"nav.brandSubtitle": "Когнитивное Ядро",
		"nav.docs": "Документация",
		"nav.roadmap": "Дорожная Карта",
		"nav.features": "Функции и Зрелость",
		"nav.tools": "Инструменты и Протоколы",
		"nav.login": "Xavier Cloud",
		"hero.badge": "LOCAL-FIRST · НАПИСАНО НА RUST",
		"hero.title": "Память для ИИ-агентов",
		"hero.titleGradient": "которая работает на вашем компьютере",
		"hero.description":
			"Xavier хранит то, что узнают ваши агенты, в SQLite на вашем компьютере и находит это по смыслу, слову или символу кода.",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "Скачать (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "КАНОНИЧЕСКАЯ ДОРОЖНАЯ КАРТА",
		"roadmap.title": "Что опубликовано",
		"features.tag": "МАТРИЦА ЗРЕЛОСТИ ФУНКЦИЙ",
		"features.title": "Что стабильно, а что экспериментально",
		"tools.tag": "НАБОР ИНСТРУМЕНТОВ И РАБОТА",
		"tools.title": "Три способа использования",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},

	ur: {
		"nav.brandSubtitle": "علمی کور",
		"nav.docs": "دستاویزات",
		"nav.roadmap": "روڈ میپ",
		"nav.features": "خصوصیات اور پختگی",
		"nav.tools": "ٹولز اور پروٹوکولز",
		"nav.login": "Xavier Cloud",
		"hero.badge": "لوکل فرسٹ · RUST میں لکھا گیا",
		"hero.title": "اے آئی ایجنٹس کے لیے میموری",
		"hero.titleGradient": "جو آپ کے اپنے کمپیوٹر پر چلتی ہے",
		"hero.description":
			"Xavier آپ کے ایجنٹس کی سیکھی ہوئی باتیں آپ کے کمپیوٹر پر SQLite میں رکھتا ہے اور انہیں معنی، لفظ یا کوڈ علامت سے ڈھونڈتا ہے۔",
		"hero.ctaCloud": "Xavier Cloud",
		"hero.ctaDaemon": "ڈاؤن لوڈ کریں (Windows / Linux / macOS Apple Silicon)",
		"roadmap.tag": "پروجیکٹ روڈ میپ",
		"roadmap.title": "کیا شائع ہو چکا ہے",
		"features.tag": "فیچر پختگی میٹرکس",
		"features.title": "کیا مستحکم ہے اور کیا تجرباتی",
		"tools.tag": "ٹول سویٹ اور طریقہ کار",
		"tools.title": "استعمال کے تین طریقے",
		"footer.rights": "© 2026 Xavier. SouthWest AI Labs.",
	},
};
