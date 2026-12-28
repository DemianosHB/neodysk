import * as React from "react"
import { X } from "lucide-react"
import { useTranslation } from "react-i18next"
import { useField } from "@/lib/field"
import { cn } from "@/lib/utils"

const categoryName = (tag: string) => /^[A-Za-z0-9-]*$/.test(tag)

/**
 * Chips with a trailing input; Enter, comma or space adds, Backspace on empty removes the last.
 * In `strict` mode, text with other characters stays in the input with an error instead of being dropped.
 */
function TagInput({
  id,
  value,
  disabled,
  remove,
  strict = false,
  invalid,
  onUnfinished,
  onChange,
}: {
  id: string
  value: string[]
  disabled: boolean
  /** The label of the button that removes a tag: "Remove category tv". */
  remove?: (tag: string) => string
  /** Restrict tags to category names and keep invalid text visible. */
  strict?: boolean
  /** The error shown while strict text is not a valid category name. */
  invalid?: string
  /** Whether the input holds text that is not a tag yet. Must be stable, such as a state setter. */
  onUnfinished?: (unfinished: boolean) => void
  onChange: (value: string[]) => void
}) {
  const { t } = useTranslation()
  const [text, setText] = React.useState("")
  const field = useField()
  const valid = (tag: string) => !strict || categoryName(tag)
  const bad = strict && !valid(text)
  const unfinished = text !== ""
  React.useEffect(() => {
    onUnfinished?.(unfinished)
    return () => onUnfinished?.(false)
  }, [unfinished, onUnfinished])
  const add = () => {
    if (bad) return
    if (text && !value.includes(text)) onChange([...value, text])
    setText("")
  }
  return (
    <>
      <div
        data-slot="tag-input"
        className={cn(
          "flex min-h-8 w-full flex-wrap items-center gap-1.5 rounded-lg border border-muted-foreground/80 px-1.5 py-1 transition-colors focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50 dark:bg-input/30",
          bad && "border-destructive focus-within:border-destructive focus-within:ring-destructive/20 dark:focus-within:ring-destructive/40",
          disabled && "pointer-events-none cursor-not-allowed opacity-50"
        )}
      >
        {value.map((tag) => (
          <span key={tag} className="flex h-6 items-center gap-1 rounded-full border border-muted-foreground/80 pr-1 pl-2.5 text-sm">
            {tag}
            <button
              type="button"
              disabled={disabled}
              aria-label={remove?.(tag) ?? t("common.remove_named", { name: tag })}
              className="-my-1 grid size-6 place-items-center rounded-full text-muted-foreground hover:text-foreground"
              onClick={(e) => {
                // This button goes away with its chip: focus the next chip's button, or the input after the last chip.
                const next = e.currentTarget.parentElement?.nextElementSibling
                const target = next?.querySelector("button") ?? next
                if (target instanceof HTMLElement) target.focus()
                onChange(value.filter((other) => other !== tag))
              }}
            >
              <X className="size-3.5" />
            </button>
          </span>
        ))}
        <input
          id={id}
          disabled={disabled}
          value={text}
          // Stops a save while strict text is not a tag, instead of saving without it.
          pattern={strict ? "[A-Za-z0-9\-]*" : undefined}
          aria-invalid={bad || field["aria-invalid"]}
          aria-describedby={[bad && `${id}-invalid`, field["aria-describedby"]].filter(Boolean).join(" ") || undefined}
          onChange={(e) => {
            // Android keyboards report commas and spaces as "Unidentified" keys, so split here too.
            const parts = e.target.value.split(/[\s,]+/)
            const rest = parts.pop() ?? ""
            if (strict) {
              const added = parts.filter((p) => p && valid(p) && !value.includes(p))
              if (added.length) onChange([...value, ...new Set(added)])
              setText([...parts.filter((p) => !valid(p)), rest].filter(Boolean).join(" "))
            } else {
              // Fork profile tags keep their existing accepted characters.
              const normalized = [...parts, rest].map((p) => p.replace(/[^A-Za-z0-9-]/g, ""))
              const tail = normalized.pop() ?? ""
              const added = normalized.filter((p) => p && !value.includes(p))
              if (added.length) onChange([...value, ...new Set(added)])
              setText(tail)
            }
          }}
          onBlur={add}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === "," || e.key === " ") {
              e.preventDefault()
              add()
            } else if (e.key === "Backspace" && !text && value.length) {
              // The input stays mounted when the last chip goes away.
              e.currentTarget.focus()
              onChange(value.slice(0, -1))
            }
          }}
          className="h-6 min-w-24 flex-1 bg-transparent px-1 text-sm outline-none"
        />
      </div>
      {bad && (
        <p id={`${id}-invalid`} role="alert" className="text-destructive text-xs">
          {invalid}
        </p>
      )}
    </>
  )
}

export { TagInput }
