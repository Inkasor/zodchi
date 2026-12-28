use crate::Case;
use zodchi_community::split::{callers, routines, view, Picked, Routine};

pub const CASES: &[Case] = &[
    ("community-split-routines", bounds),
    ("community-split-links", links),
    ("community-split-view", shows),
    ("community-split-callers", outside),
];

const MODULE: &str = "Перем Таймаут;\r
\r
// Отправляет запрос.\r
&НаСервере\r
Функция Отправить(Адрес, Знач Попыток = 3) Экспорт\r
\t// Повторить() здесь только в комментарии\r
\tТекст = \"Функция Нет()\r
\t|КонецФункции \"\"Записать()\"\" https://a//b\";\r
\tВозврат Повторить(Адрес);\r
КонецФункции\r
\r
Функция Повторить(Адрес)\r
\tДругой.Записать(1);\r
\tЭтотОбъект.Записать(2);\r
\tВозврат 1;\r
КонецФункции\r
\r
Процедура Записать(Что)\r
\tВыполнить(\"А = 1\");\r
КонецПроцедуры\r
\r
Процедура Ждать()\r
\tПодключитьОбработчикОжидания(\"отправить\", 5);\r
\tА = ОТПРАВИТЬ(1);\r
КонецПроцедуры\r
\r
Таймаут = 30;\r
";

fn named<'a>(all: &'a [Routine], name: &str) -> &'a Routine {
    all.iter().find(|one| one.name == name).unwrap()
}

/// Comments, directives and strings over several lines neither begin nor end a routine.
fn bounds() {
    let all = routines(MODULE);
    let spans: Vec<(&str, usize, usize, usize)> = all
        .iter()
        .map(|one| (one.name.as_str(), one.first, one.heading, one.last))
        .collect();
    let expected = [
        ("Отправить", 3, 5, 10),
        ("Повторить", 12, 12, 16),
        ("Записать", 18, 18, 20),
        ("Ждать", 22, 22, 25),
    ];
    assert_eq!(spans, expected);
    assert!(routines("").is_empty() && routines("function f(").len() == 1);
    let english = routines("Procedure A()\nEndProcedure\nFunction B()\nEndFunction");
    assert_eq!(
        (english[0].last, english[1].first, english[1].last),
        (2, 3, 4)
    );
    let open = routines("Процедура А()\nБ = 1;\n");
    assert_eq!((open[0].first, open[0].last), (1, 3));
}

/// A call of another object is no link; the name of a handler in a string is one.
fn links() {
    let all = routines(MODULE);
    assert_eq!(named(&all, "Отправить").calls, [1]);
    assert_eq!(named(&all, "Повторить").calls, [2]);
    assert_eq!(named(&all, "Ждать").calls, [0]);
    let hidden: Vec<bool> = all.iter().map(|one| one.hidden_calls).collect();
    assert_eq!(hidden, [false, false, true, false]);
}

fn change(places: &[usize]) -> Picked {
    Picked {
        change: places.to_vec(),
        read: Vec::new(),
    }
}

fn shows() {
    let all = routines(MODULE);
    let seen = view(MODULE, &all, &change(&[0]), 10_000);
    assert_eq!(seen.ranges, [(1, 2), (3, 10), (12, 16), (26, 28)]);
    assert_eq!(seen.callers, [23, 24]);
    assert_eq!(seen.rest, [2, 3]);
    // The chosen one and the head stay whatever the limit, only the called ones are dropped.
    let tight = view(MODULE, &all, &change(&[0]), 1);
    assert_eq!(tight.ranges, [(1, 2), (3, 10), (26, 28)]);
    assert_eq!(tight.rest, [1, 2, 3]);
    let own = view(MODULE, &all, &change(&[2, 99]), 10_000);
    assert_eq!(own.callers, [14]);
    // A routine that is only read is shown whole without its links.
    let read = Picked {
        change: vec![2],
        read: vec![0, 2],
    };
    let read = view(MODULE, &all, &read, 10_000);
    assert_eq!(read.ranges, [(1, 2), (3, 10), (18, 20), (26, 28)]);
    assert_eq!((read.callers, read.rest), (vec![14], vec![1, 3]));
}

fn outside() {
    let text = "А = API.Отправить(1);\n// API.Отправить(1)\nБ = \"API.Отправить(1)\";\napi.отправить(2); Объект.Отправить(3);\nОбъект.Отправить(4);\nОтправить(5);";
    assert_eq!(callers(text, "API", false, &["Отправить"]), [1, 4]);
    assert_eq!(callers(text, "API", true, &["Отправить"]), [1, 4, 5]);
    assert!(callers(text, "API", true, &["Иное"]).is_empty());
}
