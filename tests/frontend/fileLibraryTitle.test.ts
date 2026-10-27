import { expect, test } from "bun:test";
import { renderHook } from "./hookHarness";
import { FileLibraryTitle } from "../../src/components/FileLibraryTitle";
const nodes = (root: any): any[] => !root || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const text = (root: any): string => root == null || typeof root === "boolean" ? "" : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(text).join(" ") : text(root.props?.children);

test("failed renames keep the draft and say why", async () => {
    let editing = true;
    const h = renderHook(() => FileLibraryTitle({ title: "REC_00987", originalName: "REC_00987.wav", editing,
        onEditingChange: next => { editing = next; }, onRename: async () => { throw new Error("disk full"); } }));
    nodes(h.handle.current).find(n => n.type === "input").props.onChange({ target: { value: "Kickoff notes" } }); await h.settle();
    await nodes(h.handle.current).find(n => n.type === "form").props.onSubmit({ preventDefault() {} }); await h.settle();
    expect(editing).toBe(true);
    expect(nodes(h.handle.current).find(n => n.type === "input").props.value).toBe("Kickoff notes");
    expect(nodes(h.handle.current).find(n => n.props?.role === "alert").props.children).toContain("disk full");
    h.unmount();
});

test("a renamed file keeps its original name in view; an unrenamed one doesn't repeat it", async () => {
    const view = (title: string) => renderHook(() => FileLibraryTitle({ title, originalName: "REC_00987.wav", editing: false,
        onEditingChange: () => {}, onRename: async () => {} }));
    const renamed = view("Kickoff notes"); await renamed.settle();
    expect(text(renamed.handle.current)).toContain("from REC_00987.wav");
    const plain = view("REC_00987"); await plain.settle();
    expect(text(plain.handle.current)).not.toContain("from");
});

for (const action of ["Cancel", "Escape"]) test(`${action} discards a rename draft before reopening`, async () => {
    let editing = true;
    const h = renderHook(() => FileLibraryTitle({ title: "Original", originalName: "Original.wav", editing,
        onEditingChange: next => { editing = next; }, onRename: async () => {} }));
    nodes(h.handle.current).find(n => n.type === "input").props.onChange({ target: { value: "Discard me" } }); await h.settle();
    if (action === "Cancel") nodes(h.handle.current).find(n => n.type === "button" && n.props.children === "Cancel").props.onClick();
    else nodes(h.handle.current).find(n => n.type === "input").props.onKeyDown({key:"Escape",preventDefault(){}});
    h.rerender(); await h.settle(); editing=true; h.rerender(); await h.settle();
    expect(nodes(h.handle.current).find(n => n.type === "input").props.value).toBe("Original");
});
