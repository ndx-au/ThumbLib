# Development template

Use this template to take a product brief through a phased roadmap, issue-backed implementation and verified release gates. The repository works with any language or editor.

## Start a project

1. Choose **Use this template → Create a new repository** on GitHub. Clone the new repository. Check that `origin` points to the new project and that Issues is enabled.
2. Add the product requirements document (PRD). Replace this README with the project's purpose and contributor entry points. Keep a link to the agent guide.
3. Fill in the roadmap from the PRD. The roadmap heirachy is Milstones, Phases, then workslices. Each workslice is created as a github repo issue that is linked to from the roadmap. Plan milestones and phases across the product, then open workslice issues for the first phase in the new repository. Record their links and derive the initial state snapshot.
4. Start the first unblocked issue. Record acceptance evidence on the issue and append one progress entry at the end of the session. The inherited General entry records template setup. Continue its counter in the new project.

The [agent guide](AGENTS.md) contains the complete delivery workflow. The [roadmap scaffold](ROADMAP.md) and [workslice issue template](.github/ISSUE_TEMPLATE/workslice.md) are ready to fill in.

The bundled dotProgress specification and optional agent integration come from upstream revision `64c6d08`. Its MIT notice covers those materials. [Progress specification](.progress/README.md) · [Upstream](https://github.com/ndx-au/dotProgress) · [License](.progress/LICENSE)
