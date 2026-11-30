#let ink = rgb("182b45")
#let accent = rgb("167e83")
#let accent-soft = rgb("eaf5f3")
#let warn-ink = rgb("9a3412")
#let warn-soft = rgb("fff7ed")
#let muted = rgb("64748b")
#let border-col = rgb("d7e1ea")
#let code-bg = rgb("f2f6f9")

#let manual(title: [], subtitle: [], body) = {
  set document(
    title: "XUI UiRuntime 全流程与数据结构手册",
    author: "XUI",
    date: datetime(year: 2026, month: 11, day: 29),
  )
  set page(
    paper: "a4",
    margin: (top: 22mm, bottom: 21mm, left: 22mm, right: 20mm),
    header: context if counter(page).get().first() > 1 {
      text(size: 8pt, fill: muted)[XUI / ARCHITECTURE & LEARNING MANUAL #h(1fr) UI RUNTIME]
      v(-4pt)
      line(length: 100%, stroke: 0.5pt + border-col)
    },
    footer: context {
      text(size: 8pt, fill: muted)[工作区实现基线 · 2026-11-29 (f968957) #h(1fr) #counter(page).display("1 / 1", both: true)]
    },
  )
  set text(font: ("PingFang SC", "Arial"), size: 9.8pt, lang: "zh", fill: ink)
  set par(justify: true, leading: 0.65em, spacing: 0.82em)
  set heading(numbering: "1.1", outlined: true)
  show heading.where(level: 1): it => block(above: 0pt, below: 13pt)[
    #text(size: 21pt, weight: "bold", fill: ink)[#it]
  ]
  show heading.where(level: 2): it => block(above: 12pt, below: 6pt)[
    #text(size: 13pt, weight: "bold", fill: accent)[#it]
  ]
  show heading.where(level: 3): it => block(above: 9pt, below: 4pt)[
    #text(size: 10.5pt, weight: "bold", fill: ink)[#it]
  ]
  show raw.where(block: false): set text(font: ("Menlo", "PingFang SC"), size: 0.88em)
  show raw.where(block: true): set text(font: ("Menlo", "PingFang SC"), size: 7.6pt)
  show raw.where(block: true): it => block(
    width: 100%,
    fill: code-bg,
    stroke: 0.4pt + border-col,
    inset: 9pt,
    radius: 4pt,
    breakable: false,
  )[#it]
  set table(inset: 6.5pt, stroke: 0.5pt + border-col, align: left)
  show table.cell: set par(justify: false)
  show table.cell.where(y: 0): set text(weight: "bold", fill: accent)
  show table.cell.where(y: 0): set table.cell(fill: rgb("f5f9fb"))
  body
}

#let note(title, body) = block(
  width: 100%,
  fill: accent-soft,
  stroke: (left: 3pt + accent),
  inset: (left: 11pt, right: 11pt, top: 9pt, bottom: 9pt),
  radius: (right: 4pt),
)[
  #text(weight: "bold", fill: accent)[#title] #linebreak()
  #body
]

#let caution(title, body) = block(
  width: 100%,
  fill: warn-soft,
  stroke: (left: 3pt + rgb("ea580c")),
  inset: (left: 11pt, right: 11pt, top: 9pt, bottom: 9pt),
  radius: (right: 4pt),
)[
  #text(weight: "bold", fill: warn-ink)[#title] #linebreak()
  #body
]

#let chapter(body) = {
  pagebreak()
  body
}
