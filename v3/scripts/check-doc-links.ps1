#requires -Version 7.0
# 只检查 Git 跟踪的仓库内相对路径，不访问外网、本机安装或个人资料。
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$paths = git -C $root -c core.quotepath=false ls-files --cached --deduplicate
if ($LASTEXITCODE -ne 0 -or !$paths) { throw '无法取得 Git 跟踪文件清单' }
$known = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($path in $paths) {
    $full = [IO.Path]::GetFullPath($path, $root)
    if (![IO.File]::Exists($full)) { continue }
    while ($known.Add($full) -and $full -ne $root) {
        $full = [IO.Path]::GetDirectoryName($full)
    }
}

# PowerShell 自带的 Markdown 解析器会跳过代码示例，并解析引用式链接。
$null = ConvertFrom-Markdown -InputObject 'load'
$files = @($paths -like '*.md')
$count = 0
$missing = foreach ($file in $files) {
    $source = [IO.Path]::GetFullPath($file, $root)
    if (![IO.File]::Exists($source)) { continue }
    $doc = [Markdig.Markdown]::Parse([IO.File]::ReadAllText($source))
    foreach ($node in [Markdig.Syntax.MarkdownObjectExtensions]::Descendants($doc)) {
        if ($node -isnot [Markdig.Syntax.Inlines.LinkInline]) { continue }
        $path = ($node.Url -split '[?#]', 2)[0]
        if (!$path -or $path -match '^(?:[a-z][a-z0-9+.-]*:|[/\\])') { continue }
        $count++
        $target = [IO.Path]::GetFullPath([uri]::UnescapeDataString($path), [IO.Path]::GetDirectoryName($source))
        if (!$known.Contains([IO.Path]::TrimEndingDirectorySeparator($target))) {
            "$file -> $($node.Url)"
        }
    }
}
if ($missing) { throw ("下列链接缺少已跟踪的目标或大小写不匹配：" + [Environment]::NewLine + ($missing -join [Environment]::NewLine)) }
"通过：$($files.Count) 份 Markdown，$count 个相对链接（不含锚点校验）。"
