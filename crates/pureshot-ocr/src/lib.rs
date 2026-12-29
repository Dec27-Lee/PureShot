pub mod ai_ocr;
pub mod local_ocr;
pub mod mmmojo_ocr;
pub mod paragraph;
pub mod pp_ocr;
mod privacy;
pub mod qr;
pub mod text_format;
pub mod translate;
pub mod windows_native;

use pureshot_core::{CapturedFrame, PhysicalRect};
use thiserror::Error;

pub use ai_ocr::{
    build_convert_prompt, clean_convert_output, AiApiProtocol, AiConvertFormat, AiProviderPreset,
    AiVisionOcrConfig, AiVisionOcrEngine,
};
pub use local_ocr::{detect_local_ocr_paths, DetectedLocalOcr, LocalOcrConfig, LocalOcrEngine};
pub use paragraph::{group_paragraphs, OcrParagraph};
pub use pp_ocr::{PpOcrConfig, PpOcrEngine};
pub use privacy::{
    decode_qr_bgra_with_bounds, detect_sensitive_text, SensitiveKind, SensitiveRegion,
};
pub use qr::{decode_qr_bgra, is_safe_http_url, QrDetection};
pub use text_format::{format_ocr_text, OcrFormatting, OcrPunctuation};
pub use translate::{
    auto_target_lang, ocr_and_translate, AiTranslator, AiTranslatorConfig, FreeTranslateChannel,
    FreeWebTranslator, TranslateConfig, TranslateEngineKind, TranslateError, TranslateLine,
    TranslateRequest, TranslateResult, Translator, TranslatorKind, TARGET_LANGUAGES,
};
pub use windows_native::{WindowsOcrConfig, WindowsOcrEngine};

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("无效的图像数据：{0}")]
    InvalidImage(String),
    #[error("OCR 引擎不可用：{0}")]
    Unavailable(String),
    #[error("OCR 识别失败：{0}")]
    Failed(String),
    #[error("该引擎尚未完成本地组件配置：{0}")]
    NotConfigured(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrWord {
    pub text: String,
    pub bounds: PhysicalRect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrLine {
    pub text: String,
    pub bounds: PhysicalRect,
    pub words: Vec<OcrWord>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
}

impl OcrResult {
    /// 按行拼接全部识别文本，便于一键复制。
    pub fn full_text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrProviderKind {
    /// 本地客户端 OCR（默认首选，可配置指向本地 OCR 组件）
    LocalOcr,
    /// Windows 10/11 系统原生离线 OCR（零体积增量）
    WindowsNative,
    /// PP-OCRv4 离线模型引擎（按需下载独立模型/子进程）
    PpOcr,
    /// 多模态 AI 视觉模型 OCR（支持 OpenAI 兼容接口）
    AiVision,
    /// 自动混合模式：AI 已配置时优先 AI，不可用或失败时回退本地 OCR，再可选回退 Windows 原生
    Auto,
}

#[derive(Debug, Clone)]
pub struct OcrConfig {
    pub provider: OcrProviderKind,
    /// 首选引擎不可用时是否自动回退到 Windows 原生引擎
    pub fallback_to_windows: bool,
    pub local: LocalOcrConfig,
    pub windows: WindowsOcrConfig,
    pub pp_ocr: PpOcrConfig,
    pub ai_vision: AiVisionOcrConfig,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            provider: OcrProviderKind::LocalOcr,
            fallback_to_windows: true,
            local: LocalOcrConfig::default(),
            windows: WindowsOcrConfig::default(),
            pp_ocr: PpOcrConfig::default(),
            ai_vision: AiVisionOcrConfig::default(),
        }
    }
}

/// 统一 OCR 引擎抽象接口，便于后续在设置中心动态切换与扩展实现。
pub trait OcrEngine: Send + Sync {
    fn kind(&self) -> OcrProviderKind;
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn recognize(&self, frame: &CapturedFrame) -> Result<OcrResult, OcrError>;
}

/// 按引擎优先级生成回退链（首个元素为配置的首选引擎）。
///
/// `Auto` 混合模式的链为 `AI 视觉 → 本地 OCR →（可选）Windows 原生`；
/// `fallback_to_windows` 只控制是否追加 Windows 原生回退，不影响 `Auto` 链内 AI → 本地的降级。
pub fn fallback_plan(provider: OcrProviderKind, fallback_to_windows: bool) -> Vec<OcrProviderKind> {
    match provider {
        OcrProviderKind::Auto => {
            let mut chain = vec![OcrProviderKind::AiVision, OcrProviderKind::LocalOcr];
            if fallback_to_windows {
                chain.push(OcrProviderKind::WindowsNative);
            }
            chain
        }
        OcrProviderKind::WindowsNative => vec![OcrProviderKind::WindowsNative],
        other => {
            let mut chain = vec![other];
            if fallback_to_windows {
                chain.push(OcrProviderKind::WindowsNative);
            }
            chain
        }
    }
}

/// 按指定引擎类型构建实例；`Auto` 返回混合回退包装器。
fn create_engine_for(config: &OcrConfig, kind: OcrProviderKind) -> Box<dyn OcrEngine> {
    match kind {
        OcrProviderKind::LocalOcr => Box::new(LocalOcrEngine::new(config.local.clone())),
        OcrProviderKind::WindowsNative => Box::new(WindowsOcrEngine::new(config.windows.clone())),
        OcrProviderKind::PpOcr => Box::new(PpOcrEngine::new(config.pp_ocr.clone())),
        OcrProviderKind::AiVision => Box::new(AiVisionOcrEngine::new(config.ai_vision.clone())),
        OcrProviderKind::Auto => Box::new(AutoOcrEngine::new(config.clone())),
    }
}

/// 根据配置构建对应的 OCR 引擎实例。
pub fn create_engine(config: &OcrConfig) -> Box<dyn OcrEngine> {
    create_engine_for(config, config.provider)
}

/// 「自动（AI 已配置时优先）」混合引擎包装器：按 [`fallback_plan`] 依次尝试可用引擎。
struct AutoOcrEngine {
    config: OcrConfig,
}

impl AutoOcrEngine {
    fn new(config: OcrConfig) -> Self {
        Self { config }
    }
}

impl OcrEngine for AutoOcrEngine {
    fn kind(&self) -> OcrProviderKind {
        OcrProviderKind::Auto
    }

    fn name(&self) -> &'static str {
        "自动 OCR（AI 优先）"
    }

    fn is_available(&self) -> bool {
        fallback_plan(OcrProviderKind::Auto, self.config.fallback_to_windows)
            .into_iter()
            .any(|kind| create_engine_for(&self.config, kind).is_available())
    }

    fn recognize(&self, frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
        recognize_auto_with_provider(&self.config, frame).map(|(result, _)| result)
    }
}

/// 自动混合模式的识别链：按计划跳过不可用引擎，首个成功的结果生效；
/// 非链首引擎成功时名称附带「（已回退）」，全部失败时返回最后一个主错误或未配置提示。
fn recognize_auto_with_provider(
    config: &OcrConfig,
    frame: &CapturedFrame,
) -> Result<(OcrResult, String), OcrError> {
    let chain = fallback_plan(OcrProviderKind::Auto, config.fallback_to_windows);
    run_fallback_chain(&chain, |kind| create_engine_for(config, kind), frame)
}

/// 按给定回退链依次尝试可用引擎：不可用跳过，首个成功结果生效并标出是否发生回退；
/// 全部失败返回最后一个运行期错误，否则返回未配置提示。供自动模式与单测共用。
fn run_fallback_chain<F>(
    chain: &[OcrProviderKind],
    mut make_engine: F,
    frame: &CapturedFrame,
) -> Result<(OcrResult, String), OcrError>
where
    F: FnMut(OcrProviderKind) -> Box<dyn OcrEngine>,
{
    if frame.width() == 0 || frame.height() == 0 || frame.bgra.is_empty() {
        return Err(OcrError::InvalidImage("图像尺寸为空".into()));
    }
    let mut last_err: Option<OcrError> = None;
    for (index, kind) in chain.iter().copied().enumerate() {
        let engine = make_engine(kind);
        if !engine.is_available() {
            continue;
        }
        match engine.recognize(frame) {
            Ok(result) => {
                let name = if index == 0 {
                    engine.name().to_string()
                } else {
                    format!("{}（已回退）", engine.name())
                };
                return Ok((result, name));
            }
            Err(err) => last_err = Some(err),
        }
    }
    if let Some(err) = last_err {
        return Err(err);
    }
    Err(OcrError::NotConfigured(
        "自动 OCR 当前没有可用引擎：请在设置中心「文字识别」配置 AI 模型或本地/Windows OCR".into(),
    ))
}

/// 运行时 OCR 管理器：持有当前配置、支持热切换引擎与自动回退。
pub struct OcrManager {
    config: OcrConfig,
    engine: Box<dyn OcrEngine>,
}

impl OcrManager {
    pub fn new(config: OcrConfig) -> Self {
        let engine = create_engine(&config);
        Self { config, engine }
    }

    pub fn config(&self) -> &OcrConfig {
        &self.config
    }

    pub fn active_engine(&self) -> &dyn OcrEngine {
        self.engine.as_ref()
    }

    pub fn update_config(&mut self, config: OcrConfig) {
        self.engine = create_engine(&config);
        self.config = config;
    }

    pub fn recognize(&self, frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
        self.recognize_with_provider(frame).map(|(res, _)| res)
    }

    /// 执行 OCR 识别并返回实际生效的引擎名称（便于 UI 明确提示当前引擎或是否发生回退）。
    ///
    /// 当启用 `fallback_to_windows` 时，不仅在首选引擎未配置/不可用时自动回退，
    /// 首选引擎在运行期报错（如本地 OCR 子进程异常断开、插件版本不兼容等）时也会平滑回退至 Windows 原生 OCR。
    pub fn recognize_with_provider(
        &self,
        frame: &CapturedFrame,
    ) -> Result<(OcrResult, String), OcrError> {
        if self.config.provider == OcrProviderKind::Auto {
            return recognize_auto_with_provider(&self.config, frame);
        }
        self.recognize_with_fallback(frame, |f| {
            let fallback = WindowsOcrEngine::new(self.config.windows.clone());
            if !fallback.is_available() {
                return None;
            }
            Some((fallback.name(), fallback.recognize(f)))
        })
    }

    fn recognize_with_fallback<F>(
        &self,
        frame: &CapturedFrame,
        try_windows: F,
    ) -> Result<(OcrResult, String), OcrError>
    where
        F: FnOnce(&CapturedFrame) -> Option<(&'static str, Result<OcrResult, OcrError>)>,
    {
        if frame.width() == 0 || frame.height() == 0 || frame.bgra.is_empty() {
            return Err(OcrError::InvalidImage("图像尺寸为空".into()));
        }

        let primary_err = if self.engine.is_available() {
            match self.engine.recognize(frame) {
                Ok(r) => return Ok((r, self.engine.name().to_string())),
                Err(err) => Some(err),
            }
        } else {
            None
        };

        if self.config.fallback_to_windows && self.engine.kind() != OcrProviderKind::WindowsNative {
            if let Some((fb_name, Ok(r))) = try_windows(frame) {
                return Ok((r, format!("{fb_name}（已回退）")));
            }
        }

        if let Some(err) = primary_err {
            return Err(err);
        }

        Err(OcrError::NotConfigured(format!(
            "{} 当前未配置或不可用，请在设置中心「文字识别」页面填写对应参数",
            self.engine.name()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_defaults_to_local_ocr_and_switches_all_providers() {
        let mut mgr = OcrManager::new(OcrConfig::default());
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::LocalOcr);
        assert!(!mgr.active_engine().is_available());

        let mut cfg = OcrConfig {
            provider: OcrProviderKind::WindowsNative,
            fallback_to_windows: false,
            ..OcrConfig::default()
        };
        mgr.update_config(cfg.clone());
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::WindowsNative);

        cfg.provider = OcrProviderKind::PpOcr;
        mgr.update_config(cfg.clone());
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::PpOcr);
        assert!(!mgr.active_engine().is_available());

        cfg.provider = OcrProviderKind::AiVision;
        mgr.update_config(cfg);
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::AiVision);
        assert!(!mgr.active_engine().is_available());

        let empty = CapturedFrame {
            bounds: PhysicalRect::default(),
            bgra: Vec::new(),
        };
        assert!(matches!(
            mgr.recognize(&empty),
            Err(OcrError::InvalidImage(_))
        ));
    }

    struct FailingEngine;

    impl OcrEngine for FailingEngine {
        fn kind(&self) -> OcrProviderKind {
            OcrProviderKind::LocalOcr
        }

        fn name(&self) -> &'static str {
            "本地 OCR"
        }

        fn is_available(&self) -> bool {
            true
        }

        fn recognize(&self, _frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
            Err(OcrError::Failed("本地 OCR 子进程连接已断开".into()))
        }
    }

    #[test]
    fn runtime_failure_falls_back_to_windows_ocr_when_enabled() {
        let frame = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 4, 4),
            bgra: vec![255; 4 * 4 * 4],
        };
        let mgr_with_fb = OcrManager {
            config: OcrConfig {
                fallback_to_windows: true,
                ..OcrConfig::default()
            },
            engine: Box::new(FailingEngine),
        };
        let (res, provider) = mgr_with_fb
            .recognize_with_fallback(&frame, |_| {
                Some((
                    "Windows 原生 OCR",
                    Ok(OcrResult {
                        lines: vec![OcrLine {
                            text: "ok".into(),
                            bounds: PhysicalRect::new(0, 0, 4, 4),
                            words: Vec::new(),
                        }],
                    }),
                ))
            })
            .expect("启用回退时主引擎运行期报错应自动回退");
        assert_eq!(provider, "Windows 原生 OCR（已回退）");
        assert_eq!(res.full_text(), "ok");

        // 若关闭回退，应原样返回主引擎的运行期错误
        let mgr_no_fb = OcrManager {
            config: OcrConfig {
                fallback_to_windows: false,
                ..OcrConfig::default()
            },
            engine: Box::new(FailingEngine),
        };
        let err = mgr_no_fb
            .recognize_with_fallback(&frame, |_| panic!("禁用回退时不应调用 Windows OCR"))
            .expect_err("禁用回退时应返回主引擎错误");
        assert!(err.to_string().contains("本地 OCR 子进程连接已断开"));
    }

    struct StubEngine {
        kind: OcrProviderKind,
        name: &'static str,
        available: bool,
        result: Result<&'static str, &'static str>,
    }

    impl OcrEngine for StubEngine {
        fn kind(&self) -> OcrProviderKind {
            self.kind
        }

        fn name(&self) -> &'static str {
            self.name
        }

        fn is_available(&self) -> bool {
            self.available
        }

        fn recognize(&self, _frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
            match self.result {
                Ok(text) => Ok(OcrResult {
                    lines: vec![OcrLine {
                        text: text.into(),
                        bounds: PhysicalRect::new(0, 0, 4, 4),
                        words: Vec::new(),
                    }],
                }),
                Err(msg) => Err(OcrError::Failed(msg.into())),
            }
        }
    }

    fn non_empty_frame() -> CapturedFrame {
        CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 4, 4),
            bgra: vec![255; 4 * 4 * 4],
        }
    }

    #[test]
    fn fallback_plan_orders_engines_and_windows_fallback() {
        use OcrProviderKind::*;
        assert_eq!(fallback_plan(LocalOcr, true), vec![LocalOcr, WindowsNative]);
        assert_eq!(fallback_plan(LocalOcr, false), vec![LocalOcr]);
        assert_eq!(fallback_plan(PpOcr, true), vec![PpOcr, WindowsNative]);
        assert_eq!(fallback_plan(AiVision, true), vec![AiVision, WindowsNative]);
        assert_eq!(fallback_plan(AiVision, false), vec![AiVision]);
        assert_eq!(fallback_plan(WindowsNative, true), vec![WindowsNative]);
        assert_eq!(
            fallback_plan(Auto, true),
            vec![AiVision, LocalOcr, WindowsNative]
        );
        assert_eq!(fallback_plan(Auto, false), vec![AiVision, LocalOcr]);
    }

    #[test]
    fn fallback_chain_prefers_first_available_success_and_marks_fallback() {
        let frame = non_empty_frame();
        let chain = [
            OcrProviderKind::AiVision,
            OcrProviderKind::LocalOcr,
            OcrProviderKind::WindowsNative,
        ];

        // AI 不可用 → 本地成功，标记为已回退。
        let (res, provider) = run_fallback_chain(
            &chain,
            |kind| match kind {
                OcrProviderKind::AiVision => Box::new(StubEngine {
                    kind,
                    name: "AI 视觉模型 OCR",
                    available: false,
                    result: Ok("ai"),
                }),
                OcrProviderKind::LocalOcr => Box::new(StubEngine {
                    kind,
                    name: "本地 OCR",
                    available: true,
                    result: Ok("local"),
                }),
                other => Box::new(StubEngine {
                    kind: other,
                    name: "Windows 原生离线 OCR",
                    available: true,
                    result: Ok("win"),
                }),
            },
            &frame,
        )
        .expect("本地 OCR 应回退成功");
        assert_eq!(provider, "本地 OCR（已回退）");
        assert_eq!(res.full_text(), "local");

        // AI 可用但运行期失败 → 本地失败 → Windows 成功，标记为已回退。
        let (res, provider) = run_fallback_chain(
            &chain,
            |kind| match kind {
                OcrProviderKind::AiVision => Box::new(StubEngine {
                    kind,
                    name: "AI 视觉模型 OCR",
                    available: true,
                    result: Err("ai timeout"),
                }),
                OcrProviderKind::LocalOcr => Box::new(StubEngine {
                    kind,
                    name: "本地 OCR",
                    available: true,
                    result: Err("local broken"),
                }),
                other => Box::new(StubEngine {
                    kind: other,
                    name: "Windows 原生离线 OCR",
                    available: true,
                    result: Ok("win"),
                }),
            },
            &frame,
        )
        .expect("Windows OCR 应回退成功");
        assert_eq!(provider, "Windows 原生离线 OCR（已回退）");
        assert_eq!(res.full_text(), "win");

        // AI 成功时不应回退，也不带后缀。
        let (res, provider) = run_fallback_chain(
            &chain,
            |kind| match kind {
                OcrProviderKind::AiVision => Box::new(StubEngine {
                    kind,
                    name: "AI 视觉模型 OCR",
                    available: true,
                    result: Ok("ai-ok"),
                }),
                other => Box::new(StubEngine {
                    kind: other,
                    name: "不应调用",
                    available: true,
                    result: Err("should not be called"),
                }),
            },
            &frame,
        )
        .expect("AI 成功时直接返回");
        assert_eq!(provider, "AI 视觉模型 OCR");
        assert_eq!(res.full_text(), "ai-ok");
    }

    #[test]
    fn fallback_chain_reports_last_error_or_not_configured_when_exhausted() {
        let frame = non_empty_frame();
        let chain = [
            OcrProviderKind::AiVision,
            OcrProviderKind::LocalOcr,
            OcrProviderKind::WindowsNative,
        ];

        // 全部不可用 → NotConfigured 提示。
        let err = run_fallback_chain(
            &chain,
            |kind| {
                Box::new(StubEngine {
                    kind,
                    name: "stub",
                    available: false,
                    result: Ok("never"),
                })
            },
            &frame,
        )
        .expect_err("全部不可用应返回未配置错误");
        assert!(matches!(err, OcrError::NotConfigured(_)));
        assert!(err.to_string().contains("自动 OCR"));

        // 全部运行期失败 → 返回最后一个错误。
        let err = run_fallback_chain(
            &chain,
            |kind| {
                Box::new(StubEngine {
                    kind,
                    name: match kind {
                        OcrProviderKind::AiVision => "AI 视觉模型 OCR",
                        OcrProviderKind::LocalOcr => "本地 OCR",
                        _ => "Windows 原生离线 OCR",
                    },
                    available: true,
                    result: Err(match kind {
                        OcrProviderKind::AiVision => "ai failed",
                        OcrProviderKind::LocalOcr => "local failed",
                        _ => "windows failed",
                    }),
                })
            },
            &frame,
        )
        .expect_err("全部失败应返回错误");
        assert!(err.to_string().contains("windows failed"));
    }

    #[test]
    fn manager_auto_provider_reports_auto_kind_and_name() {
        let cfg = OcrConfig {
            provider: OcrProviderKind::Auto,
            ..OcrConfig::default()
        };
        let mgr = OcrManager::new(cfg);
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::Auto);
        assert_eq!(mgr.active_engine().name(), "自动 OCR（AI 优先）");

        let empty = CapturedFrame {
            bounds: PhysicalRect::default(),
            bgra: Vec::new(),
        };
        assert!(matches!(
            mgr.recognize(&empty),
            Err(OcrError::InvalidImage(_))
        ));
    }
}
