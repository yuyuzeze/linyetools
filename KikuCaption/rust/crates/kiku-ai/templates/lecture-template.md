{{! KikuCaption 讲座纪要模板。语法见 docs/UserGuide.md「纪要模板」。标题文字随纪要语言变化（labels.*）。 }}
# {{title}}

> {{labels.date}}：{{date}} · {{labels.meetingType}}：{{meetingType}} · {{status}}

## {{labels.summary}}

{{#if summary}}
{{summary}}
{{else}}
{{labels.empty}}
{{/if}}

{{#if topics}}
## {{labels.chapters}}

{{#each topics as topic}}
### {{@number}}. {{topic.title}}（{{topic.time}}）{{#if topic.live}} · {{labels.ongoing}}{{/if}}

{{#if topic.summary}}
{{topic.summary}}

{{/if}}
{{#each topic.points as point}}
- {{point.text}}{{#if point.time}}（{{point.time}}）{{/if}}
{{/each}}

{{/each}}
{{else}}
{{#if points}}
## {{labels.knowledge}}

{{#each points as point}}
- {{point.text}}{{#if point.time}}（{{point.time}}）{{/if}}
{{/each}}
{{else}}
## {{labels.chapters}}

{{labels.empty}}

{{/if}}
{{/if}}
## {{labels.steps}}

{{#each steps as step}}
{{@number}}. {{step.text}}{{#if step.time}}（{{step.time}}）{{/if}}
{{/each}}
{{#if steps}}
{{else}}
{{labels.empty}}
{{/if}}

## {{labels.qa}}

{{#each qa as item}}
- **{{item.question}}**{{#if item.asker}}（{{labels.asker}}：{{item.asker}}）{{/if}}{{#if item.time}}（{{item.time}}）{{/if}}
{{#if item.answer}}
  - {{item.answer}}
{{/if}}
{{/each}}
{{#if qa}}
{{else}}
{{labels.empty}}
{{/if}}

## {{labels.termsAndConcepts}}

{{#each terms as term}}
- **{{term.name}}**{{#if term.note}}：{{term.note}}{{/if}}{{#if term.heard}}（{{labels.heard}}：{{term.heard}}）{{/if}}
{{/each}}
{{#if terms}}
{{else}}
{{labels.empty}}
{{/if}}

---
{{labels.footer}}
