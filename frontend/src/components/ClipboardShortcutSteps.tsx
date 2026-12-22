import React from 'react'

export function ClipboardShortcutSteps({ isEn }: { isEn: boolean }) {
  return (
    <ol className="clipboard-shortcut-steps">
      {isEn ? (
        <>
          <li>In Shortcuts, create <strong>Copy to PC</strong> and add <strong>Get Clipboard</strong>.</li>
          <li>
            Add <strong>Get Contents of URL</strong> and paste the clipboard URL. Set the method to <code>POST</code> and the body to <code>JSON</code>. Leave headers empty.
          </li>
          <li>Add a <strong>Text</strong> field with the key <code>text</code>. Choose the <strong>Clipboard</strong> variable as its value.</li>
          <li>
            In Control Center, tap <strong>+</strong> → Add a Control → Shortcut → Choose → Copy to PC. You can also use the Action button on supported iPhones.
          </li>
        </>
      ) : (
        <>
          <li>在「快捷指令」中新建「复制到电脑」，添加<strong>「获取剪贴板」</strong>。</li>
          <li>
            添加<strong>「获取 URL 内容」</strong>，粘贴剪贴板专属链接。方法选 <code>POST</code>，请求体选 <code>JSON</code>，请求头留空。
          </li>
          <li>添加<strong>「文本」</strong>字段，键填 <code>text</code>，值选第一步的<strong>「剪贴板」变量</strong>。</li>
          <li>
            在控制中心点「＋」→「添加控制」→「快捷指令」→「选取」→「复制到电脑」。支持操作按钮的机型也可绑定该按钮。
          </li>
        </>
      )}
    </ol>
  )
}
