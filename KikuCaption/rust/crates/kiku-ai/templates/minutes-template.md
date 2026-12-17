{{! KikuCaption 默认纪要模板。语法见 docs/UserGuide.md「纪要模板」。标题文字随纪要语言变化（labels.*）。 }}
# {{title}}

> {{labels.date}}：{{date}} · {{labels.meetingType}}：{{meetingType}} · {{status}}

## {{labels.summary}}

{{#if summary}}
{{summary}}
{{else}}
{{labels.empty}}
{{/if}}

{{#if topics}}
## {{labels.topics}}

{{#each topics as topic}}
### {{@number}}. {{topic.title}}（{{topic.time}}）{{#if topic.live}} · {{labels.ongoing}}{{/if}}

{{#if topic.summary}}
{{topic.summary}}

{{/if}}
{{#each topic.points as point}}
- {{point.text}}{{#if point.time}}（{{point.time}}）{{/if}}
{{/each}}
{{#if topic.fishbone}}

**{{labels.fishbone}}：{{topic.fishbone.head}}**

{{#each topic.fishbone.bones as bone}}
- {{bone.category}}
{{#each bone.items as item}}
  - {{item}}
{{/each}}
{{/each}}
{{/if}}

{{/each}}
{{else}}
{{#if points}}
## {{labels.points}}

{{#each points as point}}
- {{point.text}}{{#if point.time}}（{{point.time}}）{{/if}}
{{/each}}
{{else}}
## {{labels.topics}}

{{labels.empty}}

{{/if}}
{{/if}}
## {{labels.conclusions}}

{{#each conclusions as item}}
- {{item}}
{{/each}}
{{#if conclusions}}
{{else}}
{{labels.empty}}
{{/if}}

## {{labels.todos}}

{{#each todos as todo}}
- [ ] {{todo.task}} — {{labels.owner}}：{{todo.owner}}{{#if todo.due}} · {{labels.due}}：{{todo.due}}{{/if}}
{{/each}}
{{#if todos}}
{{else}}
{{labels.empty}}
{{/if}}

## {{labels.terms}}

{{#each terms as term}}
- **{{term.name}}**{{#if term.note}}：{{term.note}}{{/if}}{{#if term.heard}}（{{labels.heard}}：{{term.heard}}）{{/if}}
{{/each}}
{{#if terms}}
{{else}}
{{labels.empty}}
{{/if}}

---
{{labels.footer}}
