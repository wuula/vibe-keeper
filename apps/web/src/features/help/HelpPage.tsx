import { useMemo, useState } from "react";
import { helpTopics, type HelpTopic } from "./topics";
import { Icon } from "../../components/ui";
import { useI18n } from "../../i18n";

/** Lower-cased searchable text of one topic: question, tag, short answer and every section. */
function searchableText(topic: HelpTopic): string {
  return [topic.title, topic.tag ?? "", topic.group, topic.summary, ...topic.sections.flatMap((section) => [section.title, ...section.paragraphs])].join("\n").toLocaleLowerCase();
}

/** Topics whose text contains every whitespace-separated term of the query; an empty query keeps all. */
export function filterHelpTopics(topics: HelpTopic[], query: string): HelpTopic[] {
  const terms = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
  if (terms.length === 0) return topics;
  return topics.filter((topic) => {
    const text = searchableText(topic);
    return terms.every((term) => text.includes(term));
  });
}

/** Groups in first-appearance order, keeping each group's topics in their listed order. */
function groupTopics(topics: HelpTopic[]): { name: string; topics: HelpTopic[] }[] {
  const groups = new Map<string, HelpTopic[]>();
  for (const topic of topics) groups.set(topic.group, [...(groups.get(topic.group) ?? []), topic]);
  return [...groups].map(([name, items]) => ({ name, topics: items }));
}

/** ADR0528: one column of grouped questions, all collapsed by default, filtered by a search box. */
export function HelpPage() {
  const { locale, t } = useI18n();
  const topics = useMemo(() => helpTopics(), [locale]);
  const [query, setQuery] = useState("");
  const groups = useMemo(() => groupTopics(filterHelpTopics(topics, query)), [topics, query]);
  return <section className="help-page" aria-label={t("常见问题内容")}>
    <label className="search help-search"><Icon name="search" /><input type="search" placeholder={t("搜索问题")} aria-label={t("搜索问题")} value={query} onChange={(event) => setQuery(event.target.value)} /></label>
    {groups.length === 0 ? <p className="help-empty" role="status">{t("没有找到相关问题，换个关键词试试。")}</p> : groups.map((group) => <section key={group.name} className="help-group" aria-label={group.name}>
      <h2>{group.name}</h2>
      <div className="help-list">
        {group.topics.map((topic) => <details key={topic.id} id={topic.id} className="help-item">
          <summary><span className="help-question">{topic.title}</span>{topic.tag ? <span className="help-tag">{topic.tag}</span> : null}<Icon name="chevron" /></summary>
          <div className="help-answer">
            <p className="help-summary">{topic.summary}</p>
            {topic.sections.map((section) => <section key={section.title}><h3>{section.title}</h3>{section.paragraphs.map((paragraph) => <p key={paragraph}>{paragraph}</p>)}</section>)}
          </div>
        </details>)}
      </div>
    </section>)}
  </section>;
}
