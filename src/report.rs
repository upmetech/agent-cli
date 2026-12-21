#[test]
fn escape_html() {
    assert_eq!(escape("<x>&"), "&lt;x&gt;&amp;");
}
fn escape(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
use crate::{Finding, release::Release};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
pub fn directory(root: &Path) -> Result<PathBuf> {
    let mut d = root.to_owned();
    for name in ["tmp", "doctor"] {
        d.push(name);
        if let Err(e) = fs::create_dir(&d)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        ensure!(d.symlink_metadata()?.is_dir(), "Unsafe output path");
    }
    Ok(tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(d)?
        .keep())
}
pub fn write(
    out: &Path,
    findings: &mut [Finding],
    lang: &str,
    rel: &Release,
    full: bool,
    duration: Duration,
) -> Result<u8> {
    let mut repos = BTreeMap::<String, Value>::new();
    for entry in fs::read_dir(out)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let file = entry.path().join("result.json");
            if file.is_file() {
                repos.insert(
                    entry.file_name().to_string_lossy().to_string(),
                    serde_json::from_slice(&fs::read(file)?)?,
                );
            }
        }
    }
    if lang == "ru" {
        findings.iter_mut().for_each(localize);
    }
    let code = if findings.iter().any(|f| f.level == "critical") {
        2
    } else {
        u8::from(findings.iter().any(|f| f.level == "error"))
    };
    let mode = if full { "full" } else { "quick" };
    let data = json!({"workspace_version":rel.version,"workspace_commit":rel.sha,"cli_version":env!("CARGO_PKG_VERSION"),"mode":mode,"duration_ms":duration.as_millis(),"exit_code":code,"findings":findings,"repositories":repos});
    fs::write(out.join("report.json"), serde_json::to_vec_pretty(&data)?)?;
    let ru = lang == "ru";
    let title = if ru {
        "Диагностика проекта"
    } else {
        "Workspace diagnostics"
    };
    let (status, next, checks, logs) = if ru {
        (
            "Код завершения",
            "Рекомендации",
            "Проверки репозиториев",
            "Журнал",
        )
    } else {
        ("Exit code", "Recommendations", "Repository checks", "Log")
    };
    let mut html = format!(
        r#"<!doctype html><html lang="{lang}"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'"><title>{title}</title><style>body{{margin:4vw auto;max-width:980px;padding:0 20px;font:16px/1.5 system-ui;color:#192f45;background:#f5f7fa}}article,section{{border-left:4px solid #009789;margin:10px 0;padding:14px;background:white;overflow-wrap:anywhere}}.error,.critical{{border-color:#bf3340}}.warning{{border-color:#be840d}}pre{{white-space:pre-wrap}}small{{color:#465574}}a{{color:#1560a0}}h1{{line-height:1.15}}</style><body><small>UPME / AGENT CLI &nbsp; {} · {mode}</small><h1>{title}</h1><p>Workspace {} · {status} {code} · {} ms · <a href="report.json">JSON</a></p><h2>{next}</h2>"#,
        env!("CARGO_PKG_VERSION"),
        rel.version,
        duration.as_millis()
    );
    for f in findings {
        println!(
            "{} {} {} {} {}",
            f.level, f.code, f.path, f.message, f.recommendation
        );
        html.push_str(&format!("<article class=\"{}\"><b>{} · {}</b> <code>{}</code><br>{}<br><small>{}</small></article>",f.level,f.code,f.level,escape(&f.path),escape(&f.message),escape(&f.recommendation)));
    }
    html.push_str(&format!("<h2>{checks}</h2>"));
    for (name, result) in repos {
        let link = if result["log"].is_string() {
            format!("<a href=\"{name}/make.log\">{logs}</a>")
        } else {
            String::new()
        };
        html.push_str(&format!(
            "<section><b>{}</b> {link}<pre>{}</pre></section>",
            escape(&name),
            escape(&serde_json::to_string_pretty(&result)?)
        ));
    }
    fs::write(out.join("report.html"), html + "</body></html>")?;
    println!("Report: {}", out.join("report.html").display());
    Ok(code)
}

fn localize(f: &mut Finding) {
    let (summary, action) = match f.code.as_str() {
        "WS001" => (
            "Каталог отсутствует или небезопасен",
            "Проверьте путь перед запуском sync.",
        ),
        "WS002" | "SK001" => (
            "Файл отсутствует, недоступен или отличается от эталона",
            "Сохраните нужные изменения отдельно и запустите agent-cli sync.",
        ),
        "WS011" | "WS012" => ("Неизвестный путь", "Сверьте структуру проекта с эталоном."),
        "WS013" => (
            "Установлен другой релиз workspace",
            "Запустите agent-cli sync.",
        ),
        "SK003" => (
            "Не удалось проверить стандартные навыки",
            "Проверьте ссылки и права доступа.",
        ),
        "SK004" => (
            "Дополнительный файл в стандартном навыке",
            "Вынесите расширения проекта в отдельный навык.",
        ),
        "SK005" if f.message == "Standard skill" => ("Стандартный навык", ""),
        "SK005" => ("Проектный навык. Содержимое не проверялось.", ""),
        "CFG004" => (
            "Неизвестный параметр",
            "Исправьте имя параметра в agent.toml.",
        ),
        "CFG001" => (
            "Ошибка конфигурации",
            "Проверьте синтаксис и обязательные поля agent.toml.",
        ),
        "REPO001" => (
            "Проверка репозитория не выполнена",
            "Сверьте реестр, адрес origin, профиль и доступ через gh.",
        ),
        "REPO002" => (
            "Профиль разрешает работу без шаблона",
            "Причина указана в template.reason.",
        ),
        "GIT001" => (
            "Данные Git или GitHub неполные",
            "Проверьте локальный Git и доступ через gh.",
        ),
        "GIT002" => (
            "Проблема с основной веткой",
            "Сверьте текущую ветку клона с основной веткой репозитория.",
        ),
        "GIT003" => (
            "Обнаружена незавершённая операция Git",
            "Проверьте git status и уточните состояние у владельца.",
        ),
        "GIT004" => (
            "Есть незакоммиченные изменения",
            "Проверьте изменения перед переключением ветки.",
        ),
        "GIT005" => (
            "Рабочее дерево недоступно",
            "Уточните путь и владельца перед восстановлением.",
        ),
        "GIT006" => (
            "Нет связи с удалённой веткой",
            "Проверьте наличие неопубликованных коммитов и настройки origin.",
        ),
        "GIT007" => (
            "Найден связанный PR",
            "Уточните состояние PR и актуальность работы.",
        ),
        "GIT008" => (
            "Ветка осталась после слияния",
            "Перед удалением сверяйте коммиты и согласуйте действие с владельцем.",
        ),
        "GIT009" => (
            "Ветка изменилась после закрытия PR",
            "Проверьте новые коммиты отдельно.",
        ),
        "GIT010" | "GIT011" => (
            "Длительное отсутствие активности",
            "Уточните у владельца, нужна ли ещё эта работа.",
        ),
        "GIT012" => (
            "Локальная и удалённая ветки отличаются",
            "Проверьте входящие и неопубликованные коммиты.",
        ),
        "MAKE001" => (
            "Запуск Make заблокирован",
            "Проверьте Makefile и причину отказа.",
        ),
        "MAKE002" => (
            "Быстрая проверка пропущена по профилю",
            "Для полной проверки добавьте --full.",
        ),
        "MAKE003" => (
            "Проверка завершилась с ошибкой",
            "Изучите make.log и исправьте ошибки.",
        ),
        "MAKE004" => (
            "Некорректный отчёт проверки",
            "Сверьте JSON со schema/verify.schema.json и лимитом 4 МиБ.",
        ),
        "MAKE005" => (
            "Не удалось записать результат",
            "Проверьте права на каталог и свободное место.",
        ),
        _ => return,
    };
    if matches!(
        f.code.as_str(),
        "WS001" | "WS002" | "WS011" | "WS012" | "SK001" | "SK003" | "SK004" | "SK005"
    ) {
        f.message = summary.into();
    } else {
        f.message = format!("{summary} · {}", f.message);
    }
    f.recommendation = action.into();
}
