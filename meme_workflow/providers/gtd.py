"""The one MCP server a Task worker may use, and the tools it may call. Every other mode gets no MCP server."""
SERVER = "meme-gtd"
TOOLS = (
    # Task の照合、next、PR リンク、done と、それぞれの再読
    "get_task", "list_task_comments", "update_task", "list_url_links", "create_url_link", "close_task",
    # 本人が明示的に頼んだときの、新しい Task の作成
    "list_tasks", "keyword_search", "list_templates", "get_template", "list_labels",
    "create_task", "assign_label_to_issue", "create_link", "list_issue_links",
)
